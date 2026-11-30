use crate::vault::{Destination, Vault, markdown, markdown_options};
use eframe::egui::{self, RichText, Ui};
use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};
use std::{fs, path::Path};

#[derive(Debug)]
pub struct Heading {
    pub label: String,
    pub level: usize,
}

pub struct Preview {
    events: Vec<Event<'static>>,
    pub headings: Vec<Heading>,
}

impl Preview {
    pub fn new(source: &str) -> Self {
        let rewritten = markdown(source);
        let mut headings = Vec::new();
        let mut heading: Option<Heading> = None;
        let events = Parser::new_ext(&rewritten, markdown_options())
            .map(|event| {
                match &event {
                    Event::Start(Tag::Heading { level, .. }) => {
                        heading = Some(Heading {
                            label: String::new(),
                            level: *level as usize,
                        });
                    }
                    Event::Text(text) | Event::Code(text) => {
                        if let Some(heading) = &mut heading {
                            heading.label.push_str(text);
                        }
                    }
                    Event::End(TagEnd::Heading(_)) => {
                        if let Some(heading) = heading.take() {
                            headings.push(heading);
                        }
                    }
                    _ => {}
                }
                event.into_static()
            })
            .collect();
        Self { events, headings }
    }

    pub fn heading_index(&self, fragment: &str) -> Option<usize> {
        let needle = fragment.to_lowercase();
        let slugged = slug(fragment);
        self.headings.iter().position(|heading| {
            heading.label.trim().to_lowercase() == needle || slug(&heading.label) == slugged
        })
    }

    pub fn show(
        &self,
        ui: &mut Ui,
        vault: &Vault,
        key: &str,
        jump: Option<usize>,
    ) -> Option<Destination> {
        let mut view = Renderer {
            ui,
            vault,
            key,
            jumped: None,
            jump,
            headings: 0,
            quote: 0,
            heading: None,
            link: None,
            image: None,
            metadata: false,
            code: None,
            strong: 0,
            emphasis: 0,
            strike: 0,
            lists: Vec::new(),
            cells: Vec::new(),
            row: Vec::new(),
            table: false,
            header: false,
            cell: false,
            inline: Vec::new(),
        };
        for event in &self.events {
            view.event(event);
        }
        view.flush();
        view.jumped
    }
}

fn slug(value: &str) -> String {
    value
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|ch| match ch {
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            c if c.is_whitespace() => Some('-'),
            _ => None,
        })
        .collect()
}

#[derive(Clone)]
enum Inline {
    Text(RichText),
    Link(String, String),
    Image(String, String),
}

struct Renderer<'a> {
    ui: &'a mut Ui,
    vault: &'a Vault,
    key: &'a str,
    jumped: Option<Destination>,
    jump: Option<usize>,
    headings: usize,
    quote: usize,
    heading: Option<HeadingLevel>,
    link: Option<(String, String)>,
    image: Option<(String, String)>,
    metadata: bool,
    code: Option<(String, String)>,
    strong: usize,
    emphasis: usize,
    strike: usize,
    lists: Vec<Option<u64>>,
    cells: Vec<Vec<Vec<Inline>>>,
    row: Vec<Vec<Inline>>,
    table: bool,
    header: bool,
    cell: bool,
    inline: Vec<Inline>,
}

impl Renderer<'_> {
    fn event(&mut self, event: &Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(*tag),
            Event::Text(text) => self.text(text, false),
            Event::Code(text) => self.text(text, true),
            Event::Html(text) | Event::InlineHtml(text) => self.text(text, true),
            Event::SoftBreak => self.text(" ", false),
            Event::HardBreak => self.flush(),
            Event::Rule => {
                self.flush();
                self.ui.separator();
            }
            Event::TaskListMarker(checked) => {
                if matches!(self.inline.last(), Some(Inline::Text(text)) if text.text() == "•  ")
                {
                    self.inline.pop();
                }
                self.text(if *checked { "☑  " } else { "☐  " }, false);
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: &Tag<'_>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush();
                self.ui.add_space(13.0);
                self.heading = Some(*level);
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.code = Some((
                    match kind {
                        pulldown_cmark::CodeBlockKind::Fenced(language) => language.to_string(),
                        pulldown_cmark::CodeBlockKind::Indented => String::new(),
                    },
                    String::new(),
                ));
            }
            Tag::List(start) => {
                self.flush();
                self.lists.push(*start);
            }
            Tag::Item => {
                self.flush();
                let marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}.  ");
                        *number = number.saturating_add(1);
                        marker
                    }
                    _ => "•  ".to_owned(),
                };
                self.text(&marker, false);
            }
            Tag::Emphasis => self.emphasis += 1,
            Tag::Strong => self.strong += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => self.link = Some((dest_url.to_string(), String::new())),
            Tag::Image { dest_url, .. } => self.image = Some((dest_url.to_string(), String::new())),
            Tag::Table(_) => {
                self.flush();
                self.table = true;
            }
            Tag::TableHead => self.header = true,
            Tag::TableCell => self.cell = true,
            Tag::MetadataBlock(_) => self.metadata = true,
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush();
                if self.lists.is_empty() {
                    self.ui.add_space(9.0);
                }
            }
            TagEnd::Heading(_) => {
                self.flush();
                self.heading = None;
                self.headings += 1;
                self.ui.add_space(5.0);
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_sub(1);
                self.ui.add_space(6.0);
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                self.ui.add_space(6.0);
            }
            TagEnd::Item => self.flush(),
            TagEnd::CodeBlock => {
                if let Some((language, code)) = self.code.take() {
                    egui::Frame::new()
                        .fill(self.ui.visuals().faint_bg_color)
                        .inner_margin(12)
                        .corner_radius(8)
                        .show(self.ui, |ui| {
                            if !language.is_empty() {
                                ui.label(RichText::new(language).size(12.0).weak());
                            }
                            ui.add(
                                egui::Label::new(
                                    RichText::new(code.trim_end_matches('\n')).monospace(),
                                )
                                .wrap()
                                .selectable(true),
                            );
                        });
                    self.ui.add_space(8.0);
                }
            }
            TagEnd::Emphasis => self.emphasis = self.emphasis.saturating_sub(1),
            TagEnd::Strong => self.strong = self.strong.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                if let Some((url, text)) = self.link.take() {
                    if !text.is_empty() {
                        self.inline.push(Inline::Link(url, text));
                    }
                }
            }
            TagEnd::Image => {
                if let Some((url, text)) = self.image.take() {
                    self.inline.push(Inline::Image(url, text));
                }
            }
            TagEnd::TableCell => {
                self.row.push(std::mem::take(&mut self.inline));
                self.cell = false;
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                self.cells.push(std::mem::take(&mut self.row));
                self.header = false;
            }
            TagEnd::Table => {
                self.table = false;
                let rows = std::mem::take(&mut self.cells);
                if let Some(destination) = self
                    .ui
                    .push_id(("table", self.ui.next_auto_id()), |ui| {
                        let mut destination = None;
                        egui::Grid::new("table")
                            .striped(true)
                            .min_col_width(105.0)
                            .max_col_width(260.0)
                            .spacing([19.0, 7.0])
                            .show(ui, |ui| {
                                for row in rows {
                                    for cell in row {
                                        let result = ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing.x = 0.0;
                                            render_inline(ui, cell, self.vault, self.key)
                                        });
                                        if result.inner.is_some() {
                                            destination = result.inner;
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                        destination
                    })
                    .inner
                {
                    self.jumped = Some(destination);
                }
                self.ui.add_space(10.0);
            }
            TagEnd::MetadataBlock(_) => self.metadata = false,
            _ => {}
        }
    }

    fn text(&mut self, text: &str, code_style: bool) {
        if self.metadata {
            return;
        }
        for item in [&mut self.code, &mut self.image, &mut self.link] {
            if let Some((_, buffer)) = item.as_mut() {
                buffer.push_str(text);
                return;
            }
        }
        let mut rich = RichText::new(text).size(match self.heading {
            Some(HeadingLevel::H1) => 31.0,
            Some(HeadingLevel::H2) => 25.0,
            Some(HeadingLevel::H3) => 21.0,
            Some(_) => 18.0,
            None => 16.0,
        });
        if self.heading.is_some() || self.strong > 0 || self.header {
            rich = rich.strong();
        }
        if self.emphasis > 0 {
            rich = rich.italics();
        }
        if self.strike > 0 {
            rich = rich.strikethrough();
        }
        if code_style {
            rich = rich
                .monospace()
                .background_color(self.ui.visuals().faint_bg_color);
        }
        self.inline.push(Inline::Text(rich));
    }

    fn flush(&mut self) {
        if self.inline.is_empty() || self.cell {
            return;
        }
        let items = std::mem::take(&mut self.inline);
        let row = self.ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if !self.lists.is_empty() {
                ui.add_space(15.0 * self.lists.len() as f32);
            }
            if self.quote > 0 {
                let (bar, painter) =
                    ui.allocate_painter(egui::vec2(11.0, 19.0), egui::Sense::hover());
                let x = bar.rect.left() + 2.0;
                painter.line_segment(
                    [
                        egui::pos2(x, bar.rect.top()),
                        egui::pos2(x, bar.rect.bottom()),
                    ],
                    egui::Stroke::new(2.0_f32, ui.visuals().hyperlink_color),
                );
            }
            render_inline(ui, items, self.vault, self.key)
        });
        if let Some(destination) = row.inner {
            self.jumped = Some(destination);
        }
        if self.heading.is_some() && self.jump == Some(self.headings) {
            row.response.scroll_to_me(Some(egui::Align::TOP));
        }
    }
}

fn render_inline(ui: &mut Ui, items: Vec<Inline>, vault: &Vault, key: &str) -> Option<Destination> {
    let mut clicked = None;
    for item in items {
        match item {
            Inline::Text(text) => {
                ui.add(egui::Label::new(text).wrap().selectable(true));
            }
            Inline::Link(url, label) => {
                if let Some(dest) = Destination::parse(&url) {
                    let exists = vault.resolve(key, &dest).is_some();
                    let color = if exists {
                        ui.visuals().hyperlink_color
                    } else {
                        ui.visuals().warn_fg_color
                    };
                    if ui
                        .link(RichText::new(label).size(16.0).color(color))
                        .on_hover_text(&dest.path)
                        .clicked()
                    {
                        clicked = Some(dest);
                    }
                } else if url.starts_with("https://")
                    || url.starts_with("http://")
                    || url.starts_with("mailto:")
                {
                    ui.hyperlink_to(RichText::new(label).size(16.0), url);
                } else {
                    ui.label(RichText::new(label).size(16.0));
                }
            }
            Inline::Image(url, label) => {
                let file = Destination::parse(&url).and_then(|dest| vault.image(key, &dest));
                if let Some(file) =
                    file.filter(|file| file.metadata().is_ok_and(|meta| meta.len() <= 20_000_000))
                {
                    render_image(ui, &file, &label);
                } else {
                    ui.label(RichText::new(format!("[Изображение: {label}]")).weak())
                        .on_hover_text(url);
                }
            }
        }
    }
    clicked
}

fn render_image(ui: &mut Ui, file: &Path, label: &str) {
    let stamp = fs::metadata(file)
        .ok()
        .and_then(|meta| meta.modified().ok());
    let id = format!("bytes://{stamp:?}/{}", file.display());
    let texture = ui.ctx().try_load_bytes(&id);
    if texture.is_err() {
        let Ok(bytes) = fs::read(file) else {
            ui.label(RichText::new(label).weak());
            return;
        };
        ui.ctx().include_bytes(id.clone(), bytes);
    }
    ui.add(
        egui::Image::from_uri(id)
            .max_size(egui::vec2(ui.available_width().max(80.0), 480.0))
            .alt_text(label),
    );
}
