//! Markdown → egui. Общий механизм разбора для предпросмотра и сообщений.
//! HTML не исполняется (показывается как текст), внешние изображения не
//! загружаются, ссылки открываются только по действию пользователя и только
//! со схемой http/https/mailto.

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontFamily, FontId, RichText, Ui};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Clone, Default)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
}

enum Block {
    Heading(u8, Vec<(String, Style)>),
    Para(Vec<(String, Style)>),
    Code {
        lang: String,
        text: String,
    },
    ListItem {
        ordered: Option<u64>,
        depth: usize,
        spans: Vec<(String, Style)>,
    },
    Quote(Vec<(String, Style)>),
    Hr,
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

fn parse(md: &str) -> Vec<Block> {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TABLES);
    let parser = Parser::new_ext(md, opts);
    let mut blocks: Vec<Block> = vec![];
    let mut spans: Vec<(String, Style)> = vec![];
    let mut style = Style::default();
    let mut heading: Option<u8> = None;
    let mut code: Option<(String, String)> = None;
    let mut list_stack: Vec<Option<u64>> = vec![];
    let mut quote = false;
    type TableState = (Vec<String>, Vec<Vec<String>>, Vec<String>, bool);
    let mut table: Option<TableState> = None;
    let mut cell = String::new();

    for ev in parser {
        match ev {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    heading = Some(match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        HeadingLevel::H3 => 3,
                        HeadingLevel::H4 => 4,
                        HeadingLevel::H5 => 5,
                        HeadingLevel::H6 => 6,
                    });
                    spans.clear();
                }
                Tag::Paragraph => spans.clear(),
                Tag::CodeBlock(kind) => {
                    let lang = match kind {
                        pulldown_cmark::CodeBlockKind::Fenced(l) => l.to_string(),
                        _ => String::new(),
                    };
                    code = Some((lang, String::new()));
                }
                Tag::List(first) => list_stack.push(first),
                Tag::Item => spans.clear(),
                Tag::BlockQuote(_) => {
                    quote = true;
                    spans.clear();
                }
                Tag::Emphasis => style.italic = true,
                Tag::Strong => style.bold = true,
                Tag::Strikethrough => style.strike = true,
                Tag::Link { dest_url, .. } => style.link = Some(dest_url.to_string()),
                Tag::Table(_) => table = Some((vec![], vec![], vec![], false)),
                Tag::TableHead => {
                    if let Some(t) = &mut table {
                        t.3 = true;
                        t.2.clear();
                    }
                }
                Tag::TableRow => {
                    if let Some(t) = &mut table {
                        t.2.clear();
                    }
                }
                Tag::TableCell => cell.clear(),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => {
                    if let Some(l) = heading.take() {
                        blocks.push(Block::Heading(l, std::mem::take(&mut spans)));
                    }
                }
                TagEnd::Paragraph => {
                    if quote {
                        blocks.push(Block::Quote(std::mem::take(&mut spans)));
                    } else if let Some(t) = &mut table {
                        let _ = t;
                        blocks.push(Block::Para(std::mem::take(&mut spans)));
                    } else {
                        blocks.push(Block::Para(std::mem::take(&mut spans)));
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some((lang, text)) = code.take() {
                        blocks.push(Block::Code { lang, text });
                    }
                }
                TagEnd::Item => {
                    let depth = list_stack.len().saturating_sub(1);
                    let ordered = list_stack.last().copied().flatten();
                    if let Some(Some(n)) = list_stack.last_mut() {
                        *n += 1;
                    }
                    blocks.push(Block::ListItem {
                        ordered,
                        depth,
                        spans: std::mem::take(&mut spans),
                    });
                }
                TagEnd::List(_) => {
                    list_stack.pop();
                }
                TagEnd::BlockQuote(_) => quote = false,
                TagEnd::Emphasis => style.italic = false,
                TagEnd::Strong => style.bold = false,
                TagEnd::Strikethrough => style.strike = false,
                TagEnd::Link => style.link = None,
                TagEnd::TableHead => {
                    if let Some(t) = &mut table {
                        t.0 = std::mem::take(&mut t.2);
                        t.3 = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some(t) = &mut table {
                        if !t.3 {
                            let row = std::mem::take(&mut t.2);
                            t.1.push(row);
                        }
                    }
                }
                TagEnd::TableCell => {
                    if let Some(t) = &mut table {
                        t.2.push(std::mem::take(&mut cell));
                    }
                }
                TagEnd::Table => {
                    if let Some((headers, rows, _, _)) = table.take() {
                        blocks.push(Block::Table { headers, rows });
                    }
                }
                _ => {}
            },
            Event::Text(t) => {
                if let Some((_, text)) = &mut code {
                    text.push_str(&t);
                } else if table.is_some() {
                    cell.push_str(&t);
                    spans.push((t.to_string(), style.clone()));
                } else {
                    spans.push((t.to_string(), style.clone()));
                }
            }
            Event::Code(t) => {
                let mut s = style.clone();
                s.code = true;
                if table.is_some() {
                    cell.push_str(&t);
                }
                spans.push((t.to_string(), s));
            }
            Event::SoftBreak => spans.push(("\n".into(), style.clone())),
            Event::HardBreak => spans.push(("\n".into(), style.clone())),
            Event::Rule => blocks.push(Block::Hr),
            Event::Html(h) => {
                // Блочный HTML не исполняется — показываем как обычный текст.
                blocks.push(Block::Para(vec![(h.to_string(), Style::default())]));
            }
            Event::InlineHtml(h) => {
                spans.push((h.to_string(), style.clone()));
            }
            _ => {}
        }
    }
    blocks
}

fn base_color(ui: &Ui) -> Color32 {
    ui.visuals().text_color()
}

fn span_job(spans: &[(String, Style)], ui: &Ui, size: f32, color: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = ui.available_width().min(900.0);
    for (text, st) in spans {
        let mut fmt = TextFormat {
            font_id: if st.code {
                FontId::new(size, FontFamily::Monospace)
            } else {
                FontId::new(size, FontFamily::Proportional)
            },
            color: if st.link.is_some() {
                ui.visuals().hyperlink_color
            } else {
                color
            },
            ..Default::default()
        };
        if st.bold {
            fmt.font_id.family = FontFamily::Name("bold".into());
        }
        if st.italic {
            fmt.italics = true;
        }
        if st.strike {
            fmt.strikethrough = egui::Stroke::new(1.0_f32, fmt.color);
        }
        if st.code {
            fmt.background = ui.visuals().code_bg_color;
        }
        if st.link.is_some() {
            fmt.underline = egui::Stroke::new(1.0_f32, fmt.color);
        }
        job.append(text, 0.0, fmt);
    }
    job
}

#[derive(Default)]
pub struct MessageText {
    pub menu: Option<egui::Response>,
    selection: Option<String>,
    preview: bool,
    block: usize,
}

impl MessageText {
    fn label(&mut self, ui: &mut Ui, job: LayoutJob, code: bool) {
        let label = |job| {
            let label = egui::Label::new(job);
            if code {
                label.extend()
            } else {
                label.wrap()
            }
        };
        if self.preview {
            ui.add(label(job));
            return;
        }
        self.block += 1;
        let key = ui.id().with((self.block, &job.text));
        let (origin, mut galley, response) = label(job)
            .selectable(false)
            .sense(egui::Sense::click_and_drag())
            .layout_in_ui(ui);
        let response = response.on_hover_cursor(egui::CursorIcon::Text);
        let menu = response.secondary_clicked() || response.context_menu_opened();
        if menu {
            self.menu = Some(response.clone());
        }
        let cursor_key = key.with("selection");
        let mut cursor = ui
            .data(|d| d.get_temp::<egui::text_selection::TextCursorState>(cursor_key))
            .unwrap_or_default();
        let (pos, pressed, secondary) = ui.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.primary_pressed(),
                i.pointer.secondary_down(),
            )
        });
        if pressed && !response.hovered() && !menu {
            cursor = Default::default();
            ui.data_mut(|d| d.remove::<egui::text_selection::TextCursorState>(cursor_key));
        }
        if !secondary {
            if let Some(pos) = pos {
                let at = galley.cursor_from_pos(pos - origin);
                if cursor.pointer_interaction(
                    ui,
                    &response,
                    at,
                    &galley,
                    response.dragged_by(egui::PointerButton::Primary),
                ) {
                    ui.data_mut(|d| d.insert_temp(cursor_key, cursor));
                }
            }
        }
        if let Some(range) = cursor.range(&galley).filter(|r| !r.is_empty()) {
            let text = range.slice_str(galley.text());
            if ui.input(|i| i.events.contains(&egui::Event::Copy))
                && !ui.ctx().wants_keyboard_input()
            {
                ui.ctx().copy_text(text.to_owned());
            }
            if menu {
                self.selection = Some(text.to_owned());
            }
            egui::text_selection::visuals::paint_text_selection(
                &mut galley,
                ui.visuals(),
                &range,
                None,
            );
        }
        ui.painter().galley(origin, galley, base_color(ui));
    }

    pub fn actions(&self, ui: &mut Ui) {
        if let Some(text) = &self.selection {
            if ui.button("Копировать выделенное").clicked() {
                ui.ctx().copy_text(text.clone());
                ui.close_menu();
            }
            ui.separator();
        }
    }
}

pub fn render_markdown(ui: &mut Ui, md: &str) {
    render_message(
        ui,
        md,
        &mut MessageText {
            preview: true,
            ..Default::default()
        },
    );
}

pub fn render_message(ui: &mut Ui, md: &str, message: &mut MessageText) {
    if !md.contains([
        '*', '_', '~', '[', '>', '#', '-', '|', '\n', '\x60', '\\', '&', '<',
    ]) {
        message.label(
            ui,
            LayoutJob::simple(
                md.into(),
                egui::TextStyle::Body.resolve(ui.style()),
                base_color(ui),
                f32::INFINITY,
            ),
            false,
        );
        return;
    }
    let blocks = parse(md);
    let base = base_color(ui);
    let size = egui::TextStyle::Body.resolve(ui.style()).size + 0.5;
    for b in blocks {
        match b {
            Block::Heading(level, spans) => {
                let s = match level {
                    1 => size * 1.6,
                    2 => size * 1.4,
                    3 => size * 1.25,
                    _ => size * 1.1,
                };
                let mut job = span_job(&spans, ui, s, base);
                for sec in &mut job.sections {
                    sec.format.font_id.size = s;
                    sec.format.color = base;
                }
                message.label(ui, job, false);
                ui.add_space(2.0);
            }
            Block::Para(spans) => {
                render_spans(message, ui, &spans, size, base);
            }
            Block::Quote(spans) => {
                ui.horizontal(|ui| {
                    let r = ui.available_rect_before_wrap();
                    ui.painter().vline(
                        r.left() + 2.0,
                        r.top()..=r.top() + size * 1.5,
                        egui::Stroke::new(3.0_f32, ui.visuals().weak_text_color()),
                    );
                    ui.add_space(10.0);
                    ui.vertical(|ui| {
                        render_spans(message, ui, &spans, size, ui.visuals().weak_text_color());
                    });
                });
            }
            Block::Code { lang, text } => {
                egui::Frame::none()
                    .fill(ui.visuals().code_bg_color)
                    .inner_margin(8.0)
                    .rounding(4.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if !lang.is_empty() {
                                ui.weak(RichText::new(&lang).monospace().size(size * 0.85));
                            }
                            if ui.small_button(crate::strings::COPY_CODE).clicked() {
                                ui.ctx().copy_text(text.clone());
                            }
                        });
                        egui::ScrollArea::horizontal()
                            .id_salt(("code", ui.next_auto_id()))
                            .show(ui, |ui| {
                                message.label(
                                    ui,
                                    LayoutJob::simple(
                                        text.clone(),
                                        FontId::monospace(size * 0.95),
                                        base,
                                        f32::INFINITY,
                                    ),
                                    true,
                                );
                            });
                    });
                ui.add_space(2.0);
            }
            Block::ListItem {
                ordered,
                depth,
                spans,
            } => {
                ui.horizontal(|ui| {
                    ui.add_space(depth as f32 * 16.0);
                    let marker = match ordered {
                        Some(n) => format!("{n}."),
                        None => "•".to_string(),
                    };
                    ui.weak(marker);
                    ui.vertical(|ui| {
                        render_spans(message, ui, &spans, size, base);
                    });
                });
            }
            Block::Hr => {
                ui.add_space(4.0);
                let r = ui.available_rect_before_wrap();
                ui.painter().hline(
                    r.left()..=r.right(),
                    r.top(),
                    egui::Stroke::new(1.0_f32, ui.visuals().widgets.noninteractive.bg_stroke.color),
                );
                ui.add_space(6.0);
            }
            Block::Table { headers, rows } => {
                render_table(ui, &headers, &rows, size);
                ui.add_space(2.0);
            }
        }
    }
}

fn render_table(ui: &mut Ui, headers: &[String], rows: &[Vec<String>], size: f32) {
    if headers.is_empty() {
        return;
    }
    let columns = headers.len();
    let width = (ui.available_width() / columns as f32).clamp(88.0, 240.0);
    let line = egui::Stroke::new(1.0_f32, ui.visuals().text_color().gamma_multiply(0.35));
    egui::ScrollArea::horizontal()
        .id_salt(("table", ui.next_auto_id()))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (index, row) in std::iter::once(headers)
                .chain(rows.iter().map(Vec::as_slice))
                .enumerate()
            {
                let font = if index == 0 {
                    FontId::new(size, FontFamily::Name("bold".into()))
                } else {
                    FontId::proportional(size)
                };
                let cells: Vec<_> = row
                    .iter()
                    .map(|cell| {
                        ui.painter().layout(
                            cell.clone(),
                            font.clone(),
                            base_color(ui),
                            width - 18.0,
                        )
                    })
                    .collect();
                let height = cells.iter().map(|c| c.size().y).fold(size, f32::max) + 12.0;
                let (rect, _) = ui.allocate_exact_size(
                    egui::vec2(width * columns as f32, height),
                    egui::Sense::hover(),
                );
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let fill = if index == 0 {
                    base_color(ui).gamma_multiply(0.15)
                } else if index % 2 == 0 {
                    ui.visuals().faint_bg_color
                } else {
                    Color32::TRANSPARENT
                };
                ui.painter().rect(rect, 0.0, fill, line);
                for (col, cell) in cells.into_iter().enumerate() {
                    let x = rect.left() + col as f32 * width;
                    if col > 0 {
                        ui.painter().vline(x, rect.y_range(), line);
                    }
                    ui.painter().galley(
                        egui::pos2(x + 9.0, rect.top() + 6.0),
                        cell,
                        base_color(ui),
                    );
                }
            }
        });
}

fn render_spans(
    message: &mut MessageText,
    ui: &mut Ui,
    spans: &[(String, Style)],
    size: f32,
    base: Color32,
) {
    // Ссылки рендерятся отдельными кликабельными метками, остальное — LayoutJob.
    let mut group: Vec<(String, Style)> = vec![];
    let mut flush = |ui: &mut Ui, group: &mut Vec<(String, Style)>| {
        if !group.is_empty() {
            let job = span_job(group, ui, size, base);
            message.label(ui, job, false);
            group.clear();
        }
    };
    for (text, st) in spans {
        if let Some(url) = &st.link {
            flush(ui, &mut group);
            let label = ui.add(
                egui::Label::new(
                    RichText::new(text)
                        .color(ui.visuals().hyperlink_color)
                        .underline(),
                )
                .sense(egui::Sense::click()),
            );
            if label.clicked() {
                open_url(url);
            }
            label.on_hover_text(url);
        } else {
            group.push((text.clone(), st.clone()));
        }
    }
    flush(ui, &mut group);
}

/// Открытие ссылки только по действию пользователя, схема проверяется.
pub fn open_url(url: &str) {
    let ok_scheme =
        url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:");
    let safe_chars = !url
        .chars()
        .any(|c| c.is_control() || c == '"' || c == '&' || c == '|' || c == '<' || c == '>');
    if ok_scheme && safe_chars {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
}

/// Исходный текст без разметки для «Копировать текст».
pub fn plain_text(md: &str) -> String {
    let blocks = parse(md);
    let mut out = String::new();
    for b in blocks {
        match b {
            Block::Heading(_, spans) | Block::Para(spans) | Block::Quote(spans) => {
                for (t, _) in spans {
                    out.push_str(&t);
                }
                out.push('\n');
            }
            Block::Code { text, .. } => {
                out.push_str(&text);
                out.push('\n');
            }
            Block::ListItem { spans, .. } => {
                for (t, _) in spans {
                    out.push_str(&t);
                }
                out.push('\n');
            }
            Block::Table { headers, rows } => {
                out.push_str(&headers.join(" | "));
                out.push('\n');
                for r in rows {
                    out.push_str(&r.join(" | "));
                    out.push('\n');
                }
            }
            Block::Hr => out.push_str("---\n"),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_survives_right_click_and_ignores_cut() {
        use egui::{Event, Modifiers, PointerButton::*};
        let ctx = egui::Context::default();
        let draw = |events| {
            ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let mut msg = MessageText::default();
                        render_message(ui, "hello *world*", &mut msg);
                        if let Some(response) = &msg.menu {
                            response.context_menu(|ui| msg.actions(ui));
                        }
                    });
                },
            )
        };
        let find = |out: &egui::FullOutput, word: &str| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == word => {
                        Some(t.pos + t.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {word}"))
        };
        let center = find(&draw(vec![]), "hello world");
        let p = center - egui::vec2(16., 0.);
        let click = |pos, button| {
            let press = |pressed| {
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ]
            };
            draw(press(true));
            draw(press(false))
        };
        click(p, Primary);
        click(p, Primary);
        assert_eq!(draw(vec![Event::Copy]).platform_output.copied_text, "hello");
        click(p, Secondary);
        draw(vec![]);
        let copy = find(&draw(vec![]), "Копировать выделенное");
        assert_eq!(click(copy, Primary).platform_output.copied_text, "hello");
        assert!(draw(vec![Event::Cut])
            .platform_output
            .copied_text
            .is_empty());
        find(&draw(vec![]), "hello world");
    }

    #[test]
    fn parses_example_message() {
        let md = "**Проверка голосовой связи**\n\n1. Подключи гарнитуру.\n2. Выбери режим *Gaming*.\n\n| Устройство | Состояние |\n| --- | --- |\n| Микрофон | Включён |\n\n```rust\nlet frame_ms = 5;\n```\n";
        let blocks = parse(md);
        assert!(matches!(blocks[0], Block::Heading(_, _)) | matches!(blocks[0], Block::Para(_)));
        assert!(blocks
            .iter()
            .any(|b| matches!(b, Block::Code { lang, .. } if lang == "rust")));
        assert!(blocks.iter().any(
            |b| matches!(b, Block::Table { headers, rows } if headers.len() == 2 && rows.len() == 1)
        ));
        assert!(blocks.iter().any(|b| matches!(
            b,
            Block::ListItem {
                ordered: Some(_),
                ..
            }
        )));
    }

    #[test]
    fn html_is_text_not_executed() {
        let blocks = parse("<script>alert(1)</script>");
        match &blocks[0] {
            Block::Para(spans) => {
                assert!(spans.iter().any(|(t, _)| t.contains("script")));
            }
            _ => panic!("HTML должен остаться текстом"),
        }
    }

    #[test]
    fn inline_code_and_strike() {
        let blocks = parse("~~удалено~~ и `код`");
        match &blocks[0] {
            Block::Para(spans) => {
                assert!(spans.iter().any(|(_, s)| s.strike));
                assert!(spans.iter().any(|(_, s)| s.code));
            }
            _ => panic!(),
        }
    }
}
