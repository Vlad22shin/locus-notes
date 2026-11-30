use crate::{
    graph::Graph,
    preview::Preview,
    vault::{Destination, Vault, join, parent, title},
};
use anyhow::{Context, Result};
use chrono::Local;
use eframe::egui::{
    self, Align, Button, Color32, Context as EguiContext, FontId, Key, Layout, Modifiers, RichText,
    ScrollArea, TextEdit, TextStyle, Ui,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

const SAVE_DELAY: Duration = Duration::from_millis(750);
const PREFS_KEY: &str = "locus-session-v1";

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Mode {
    #[default]
    Editor,
    Split,
    Preview,
    Graph,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    root: Option<PathBuf>,
    tabs: Vec<String>,
    active: Option<String>,
    light: bool,
    hide_context: bool,
    mode: Mode,
}

struct Tab {
    key: String,
    draft: String,
    dirty_at: Option<Instant>,
    save_error: Option<String>,
    preview: Option<Preview>,
}

impl Tab {
    fn new(key: String, draft: String) -> Self {
        Self {
            key,
            draft,
            dirty_at: None,
            save_error: None,
            preview: None,
        }
    }

    fn preview(&mut self) -> &Preview {
        self.preview
            .get_or_insert_with(|| Preview::new(&self.draft))
    }
}

#[derive(Clone)]
enum Action {
    OpenVault,
    Refresh,
    NewNote,
    NewFolder,
    Daily,
    Open(String),
    CloseTab(String),
    SearchTag(String),
    Follow(Destination),
    Jump(usize),
    Rename,
    Trash,
    ToggleGraph,
}

#[derive(Clone)]
enum DialogKind {
    Note,
    Folder,
    Rename(String),
    Trash(String),
    Reload,
    Exit,
}

struct Dialog {
    kind: DialogKind,
    name: String,
    folder: String,
    error: Option<String>,
    focus: bool,
}

impl Dialog {
    fn new(kind: DialogKind, folder: String, name: String) -> Self {
        Self {
            kind,
            name,
            folder,
            error: None,
            focus: true,
        }
    }
}

struct Scan {
    rx: Receiver<Result<Vault>>,
    restore: bool,
}

pub struct Locus {
    prefs: Preferences,
    vault: Option<Vault>,
    scan: Option<Scan>,
    tabs: Vec<Tab>,
    active: Option<String>,
    folder: String,
    query: String,
    focus_search: bool,
    focus_editor: bool,
    jump: Option<usize>,
    mode: Mode,
    last_text_mode: Mode,
    graph: Option<Graph>,
    local_graph: bool,
    dialog: Option<Dialog>,
    status: Option<String>,
    close_allowed: bool,
}

impl Locus {
    pub fn new(cc: &eframe::CreationContext<'_>, path: Option<PathBuf>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let prefs: Preferences = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, PREFS_KEY))
            .unwrap_or_default();
        apply_theme(&cc.egui_ctx, prefs.light);
        let restore = path.is_none();
        let initial_path = path.or_else(|| prefs.root.clone());
        let mode = prefs.mode;
        let mut app = Self {
            prefs,
            vault: None,
            scan: None,
            tabs: Vec::new(),
            active: None,
            folder: String::new(),
            query: String::new(),
            focus_search: false,
            focus_editor: false,
            jump: None,
            mode,
            last_text_mode: if mode == Mode::Graph {
                Mode::Editor
            } else {
                mode
            },
            graph: None,
            local_graph: false,
            dialog: None,
            status: None,
            close_allowed: false,
        };
        if let Some(path) = initial_path {
            app.scan_vault(path, restore, &cc.egui_ctx);
        }
        app
    }

    fn scan_vault(&mut self, root: PathBuf, restore: bool, ctx: &EguiContext) {
        let (sender, rx) = mpsc::sync_channel(1);
        let ctx = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("vault-index".to_owned())
            .spawn(move || {
                let _ = sender.send(Vault::open(root));
                ctx.request_repaint();
            });
        match worker {
            Ok(_) => self.scan = Some(Scan { rx, restore }),
            Err(error) => {
                self.status = Some(format!("Не удалось запустить индексирование: {error}"))
            }
        }
    }

    fn finish_scan(&mut self) {
        let Some(scan) = &self.scan else { return };
        let result = match scan.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("Индексирование прервано")),
            Err(TryRecvError::Empty) => return,
        };
        let restore = scan.restore;
        self.scan = None;
        match result {
            Ok(vault) => {
                let (tabs, active) = if restore {
                    if self.vault.is_some() {
                        (
                            self.tabs.iter().map(|tab| tab.key.clone()).collect(),
                            self.active.clone(),
                        )
                    } else {
                        (self.prefs.tabs.clone(), self.prefs.active.clone())
                    }
                } else {
                    (Vec::new(), None)
                };
                let skipped = vault.skipped;
                self.prefs.root = Some(vault.root.clone());
                self.vault = Some(vault);
                self.tabs.clear();
                self.active = None;
                self.folder.clear();
                self.query.clear();
                self.graph = None;
                self.status = (skipped > 0)
                    .then(|| format!("Пропущено недоступных файлов и папок: {skipped}"));
                for key in tabs {
                    self.open_note(&key);
                }
                if let Some(active) = active {
                    self.open_note(&active);
                }
            }
            Err(error) => self.status = Some(format!("{error:#}")),
        }
    }

    fn tab_index(&self) -> Option<usize> {
        let active = self.active.as_deref()?;
        self.tabs.iter().position(|tab| tab.key == active)
    }

    fn open_note(&mut self, key: &str) {
        let Some(note) = self.vault.as_ref().and_then(|vault| vault.notes.get(key)) else {
            return;
        };
        if !self.tabs.iter().any(|tab| tab.key == key) {
            self.tabs.push(Tab::new(key.to_owned(), note.text.clone()));
        }
        if self.active.as_deref() != Some(key) {
            self.jump = None;
            self.focus_editor = false;
            if self.local_graph {
                self.graph = None;
            }
        }
        self.folder = parent(key).to_owned();
        self.active = Some(key.to_owned());
    }

    fn close_tab(&mut self, key: &str) -> Result<()> {
        let Some(index) = self.tabs.iter().position(|tab| tab.key == key) else {
            return Ok(());
        };
        self.save_tab(index)?;
        self.tabs.remove(index);
        if self.active.as_deref() == Some(key) {
            self.active = None;
            self.graph = None;
            if let Some(next) = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))) {
                self.open_note(&next.key.clone());
            }
        }
        Ok(())
    }

    fn save_tab(&mut self, index: usize) -> Result<()> {
        let tab = &mut self.tabs[index];
        if tab.dirty_at.is_none() {
            return Ok(());
        }
        let vault = self.vault.as_mut().context("Хранилище не открыто")?;
        match vault.save(&tab.key, &tab.draft) {
            Ok(()) => {
                tab.dirty_at = None;
                tab.save_error = None;
                self.graph = None;
                Ok(())
            }
            Err(error) => {
                tab.save_error = Some(format!("{error:#}"));
                Err(error)
            }
        }
    }

    fn save_all(&mut self) -> Result<()> {
        let mut first = None;
        for index in 0..self.tabs.len() {
            if let Err(error) = self.save_tab(index) {
                first.get_or_insert(error);
            }
        }
        first.map_or(Ok(()), Err)
    }

    fn autosave(&mut self, ctx: &EguiContext) {
        for index in 0..self.tabs.len() {
            let tab = &self.tabs[index];
            if let Some(edited) = tab.dirty_at.filter(|_| tab.save_error.is_none()) {
                let remaining = SAVE_DELAY.saturating_sub(edited.elapsed());
                if remaining.is_zero() {
                    let _ = self.save_tab(index);
                } else {
                    ctx.request_repaint_after(remaining);
                }
            }
        }
    }

    fn switch_mode(&mut self, mode: Mode) {
        if mode != Mode::Graph {
            self.last_text_mode = mode;
        }
        self.mode = mode;
    }

    fn reveal_note(&mut self, key: &str) {
        self.open_note(key);
        if self.mode == Mode::Graph {
            self.switch_mode(self.last_text_mode);
        }
    }

    fn action(&mut self, action: Action, ctx: &EguiContext) -> Result<()> {
        if self.scan.is_some() {
            return Ok(());
        }
        self.status = None;
        match action {
            Action::OpenVault => {
                self.save_all()?;
                let mut dialog = rfd::FileDialog::new().set_title("Открыть папку с заметками");
                if let Some(vault) = &self.vault {
                    dialog = dialog.set_directory(&vault.root);
                }
                if let Some(root) = dialog.pick_folder() {
                    let same = self.vault.as_ref().is_some_and(|vault| {
                        root.canonicalize()
                            .is_ok_and(|candidate| candidate == vault.root)
                    });
                    self.scan_vault(root, same, ctx);
                }
            }
            Action::Refresh => {
                if let Some(root) = self.vault.as_ref().map(|vault| vault.root.clone()) {
                    if let Err(error) = self.save_all() {
                        let mut dialog =
                            Dialog::new(DialogKind::Reload, String::new(), String::new());
                        dialog.error = Some(format!("{error:#}"));
                        self.dialog = Some(dialog);
                    } else {
                        self.scan_vault(root, true, ctx);
                    }
                }
            }
            Action::NewNote => {
                self.dialog = Some(Dialog::new(
                    DialogKind::Note,
                    self.folder.clone(),
                    String::new(),
                ))
            }
            Action::NewFolder => {
                self.dialog = Some(Dialog::new(
                    DialogKind::Folder,
                    self.folder.clone(),
                    String::new(),
                ))
            }
            Action::Daily => {
                let today = Local::now().format("%Y-%m-%d").to_string();
                let vault = self.vault.as_mut().context("Откройте хранилище")?;
                if !vault.folders.contains("Ежедневник") {
                    vault.create_folder("", "Ежедневник")?;
                }
                let key = join("Ежедневник", &format!("{today}.md"));
                if !vault.notes.contains_key(&key) {
                    vault.create("Ежедневник", &today, &format!("# {today}\n\n"))?;
                    self.graph = None;
                }
                self.reveal_note(&key);
                if self.mode == Mode::Preview {
                    self.switch_mode(Mode::Editor);
                }
                self.focus_editor = true;
            }
            Action::Open(key) => self.reveal_note(&key),
            Action::CloseTab(key) => self.close_tab(&key)?,
            Action::SearchTag(tag) => {
                self.query = format!("tag:{tag}");
                self.focus_search = true;
            }
            Action::Follow(dest) => self.follow(dest)?,
            Action::Jump(index) => {
                if self.mode == Mode::Editor {
                    self.switch_mode(Mode::Split);
                }
                self.jump = Some(index);
            }
            Action::Rename => {
                if let Some(key) = &self.active {
                    self.dialog = Some(Dialog::new(
                        DialogKind::Rename(key.clone()),
                        parent(key).to_owned(),
                        title(key).to_owned(),
                    ));
                }
            }
            Action::Trash => {
                if let Some(key) = &self.active {
                    self.dialog = Some(Dialog::new(
                        DialogKind::Trash(key.clone()),
                        String::new(),
                        String::new(),
                    ));
                }
            }
            Action::ToggleGraph => {
                if self.mode == Mode::Graph {
                    self.switch_mode(self.last_text_mode);
                } else {
                    self.switch_mode(Mode::Graph);
                }
            }
        }
        Ok(())
    }

    fn follow(&mut self, dest: Destination) -> Result<()> {
        let Some(active) = &self.active else {
            return Ok(());
        };
        let vault = self.vault.as_ref().context("Откройте хранилище")?;
        if let Some(key) = vault.resolve(active, &dest).map(str::to_owned) {
            self.open_note(&key);
            if let Some(fragment) = dest.heading {
                let index = self.tab_index().expect("selected tab");
                self.jump = self.tabs[index].preview().heading_index(&fragment);
                if self.jump.is_none() {
                    self.status = Some(format!("Заголовок «{fragment}» не найден"));
                }
            }
        } else if dest.wiki && !dest.path.is_empty() {
            let path = dest.path.trim_start_matches('/');
            let (folder, name) = path.rsplit_once('/').unwrap_or((&self.folder, path));
            if folder.is_empty() || vault.folders.contains(folder) {
                self.dialog = Some(Dialog::new(
                    DialogKind::Note,
                    folder.to_owned(),
                    title(name).to_owned(),
                ));
            } else {
                self.status = Some(format!("Папка ссылки не найдена: {folder}"));
            }
        } else {
            self.status = Some(format!("Ссылка не найдена: {}", dest.path));
        }
        Ok(())
    }

    fn apply_dialog(&mut self, dialog: &Dialog, ctx: &EguiContext) -> Result<()> {
        match &dialog.kind {
            DialogKind::Exit => {
                self.close_allowed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            DialogKind::Reload => {
                let root = self
                    .vault
                    .as_ref()
                    .context("Хранилище не открыто")?
                    .root
                    .clone();
                self.scan_vault(root, true, ctx);
            }
            DialogKind::Note => {
                let key = self
                    .vault
                    .as_mut()
                    .context("Хранилище не открыто")?
                    .create(&dialog.folder, &dialog.name, "")?;
                self.graph = None;
                self.reveal_note(&key);
                if self.mode == Mode::Preview {
                    self.switch_mode(Mode::Editor);
                }
                self.focus_editor = true;
            }
            DialogKind::Folder => {
                self.folder = self
                    .vault
                    .as_mut()
                    .context("Хранилище не открыто")?
                    .create_folder(&dialog.folder, &dialog.name)?;
            }
            DialogKind::Rename(key) => {
                let index = self
                    .tabs
                    .iter()
                    .position(|tab| tab.key == *key)
                    .context("Вкладка закрыта")?;
                self.save_tab(index)?;
                let updated = self
                    .vault
                    .as_mut()
                    .context("Хранилище не открыто")?
                    .rename(key, &dialog.folder, &dialog.name)?;
                self.tabs[index].key.clone_from(&updated);
                self.active = Some(updated.clone());
                self.folder = parent(&updated).to_owned();
                self.graph = None;
            }
            DialogKind::Trash(key) => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.key == *key) {
                    self.save_tab(index)?;
                }
                self.vault
                    .as_mut()
                    .context("Хранилище не открыто")?
                    .trash(key)?;
                self.close_tab(key)?;
                self.graph = None;
            }
        }
        Ok(())
    }

    fn show_dialog(&mut self, ctx: &EguiContext) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let caption = match dialog.kind {
            DialogKind::Note => "Новая заметка",
            DialogKind::Folder => "Новая папка",
            DialogKind::Rename(_) => "Переименовать или переместить",
            DialogKind::Trash(_) => "Переместить в корзину",
            DialogKind::Reload => "Обновить с диска",
            DialogKind::Exit => "Закрыть Locus Notes",
        };
        let mut submit = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::new("locus_dialog")).show(ctx, |ui| {
            ui.set_width(390.0);
            ui.heading(caption);
            ui.add_space(8.0);
            match &dialog.kind {
                DialogKind::Note | DialogKind::Folder | DialogKind::Rename(_) => {
                    let field = ui.add(TextEdit::singleline(&mut dialog.name)
                        .hint_text("Имя").desired_width(f32::INFINITY));
                    if dialog.focus {
                        field.request_focus();
                        dialog.focus = false;
                    }
                    submit |= field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
                    if let Some(vault) = &self.vault {
                        egui::ComboBox::from_id_salt("destination")
                            .selected_text(if dialog.folder.is_empty() { "Корень хранилища" } else { &dialog.folder })
                            .width(365.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut dialog.folder, String::new(), "Корень хранилища");
                                for folder in &vault.folders {
                                    ui.selectable_value(&mut dialog.folder, folder.clone(), folder);
                                }
                            });
                    }
                    if matches!(dialog.kind, DialogKind::Rename(_)) {
                        ui.label(RichText::new("После перемещения проверьте ссылки на заметку.").weak());
                    }
                }
                DialogKind::Trash(key) => {
                    ui.label(format!("«{}» будет перемещена в папку .locus-trash внутри хранилища.", title(key)));
                }
                DialogKind::Reload => {
                    ui.label("Заново загрузить файлы и отбросить несохранённые правки?");
                }
                DialogKind::Exit => {
                    ui.label("Часть правок не удалось сохранить. Закрыть приложение и отбросить эти правки?");
                }
            }
            if let Some(error) = &dialog.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.add_space(9.0);
            ui.horizontal(|ui| {
                let label = match dialog.kind {
                    DialogKind::Note | DialogKind::Folder => "Создать",
                    DialogKind::Rename(_) => "Переместить",
                    DialogKind::Trash(_) => "В корзину",
                    DialogKind::Reload => "Отбросить и обновить",
                    DialogKind::Exit => "Закрыть без сохранения",
                };
                submit |= primary(ui, label).clicked();
                cancel |= ui.button("Отмена").clicked();
            });
        });
        cancel |= ctx.input(|input| input.key_pressed(Key::Escape));
        if cancel {
            return;
        }
        if submit {
            match self.apply_dialog(&dialog, ctx) {
                Ok(()) => return,
                Err(error) => dialog.error = Some(format!("{error:#}")),
            }
        }
        self.dialog = Some(dialog);
    }

    fn shortcuts(&mut self, ctx: &EguiContext) -> Option<Action> {
        let consume = |mods, key| ctx.input_mut(|input| input.consume_key(mods, key));
        if consume(Modifiers::CTRL, Key::S) {
            self.status = self.save_all().err().map(|error| format!("{error:#}"));
        }
        if consume(Modifiers::CTRL, Key::P) {
            self.focus_search = true;
        }
        if consume(Modifiers::CTRL, Key::O) {
            return Some(Action::OpenVault);
        }
        if self.vault.is_some() {
            if consume(Modifiers::CTRL, Key::N) {
                return Some(Action::NewNote);
            }
            if consume(Modifiers::CTRL, Key::G) {
                return Some(Action::ToggleGraph);
            }
            if consume(Modifiers::CTRL, Key::W) {
                return self.active.clone().map(Action::CloseTab);
            }
            if consume(Modifiers::NONE, Key::F5) {
                return Some(Action::Refresh);
            }
        }
        None
    }

    fn top(&mut self, ctx: &EguiContext, action: &mut Option<Action>) {
        egui::TopBottomPanel::top("top")
            .exact_height(60.0)
            .show(ctx, |ui| {
                ui.add_space(9.0);
                ui.horizontal(|ui| {
                    ui.add_space(11.0);
                    mark(ui);
                    ui.label(RichText::new("Locus Notes").size(21.0).strong());
                    ui.add_space(5.0);
                    ui.separator();
                    if let Some(vault) = &self.vault {
                        ui.label(RichText::new(vault.label()).size(14.0).weak())
                            .on_hover_text(vault.root.display().to_string());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(12.0);
                        if ui
                            .button(if self.prefs.light {
                                "Тёмная тема"
                            } else {
                                "Светлая тема"
                            })
                            .clicked()
                        {
                            self.prefs.light = !self.prefs.light;
                            apply_theme(ctx, self.prefs.light);
                        }
                        if ui.button("Открыть папку").on_hover_text("Ctrl+O").clicked()
                        {
                            *action = Some(Action::OpenVault);
                        }
                        if self.vault.is_some()
                            && ui
                                .button("Сегодня")
                                .on_hover_text("Ежедневная заметка")
                                .clicked()
                        {
                            *action = Some(Action::Daily);
                        }
                    });
                });
            });
    }

    fn status_bar(&self, ctx: &EguiContext) {
        egui::TopBottomPanel::bottom("status")
            .exact_height(26.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.add_space(11.0);
                    if self.scan.is_some() {
                        ui.spinner();
                        ui.label(RichText::new("Индексирование хранилища…").size(12.0).weak());
                    } else if let Some(error) = &self.status {
                        ui.colored_label(ui.visuals().warn_fg_color, error);
                    } else if let Some(vault) = &self.vault {
                        ui.label(
                            RichText::new(format!("Заметок: {}", vault.notes.len()))
                                .size(12.0)
                                .weak(),
                        );
                    }
                    if let Some(index) = self.tab_index() {
                        let tab = &self.tabs[index];
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_space(11.0);
                            let (status, color) = if tab.save_error.is_some() {
                                ("Ошибка сохранения", ui.visuals().error_fg_color)
                            } else if tab.dirty_at.is_some() {
                                ("Сохранение…", ui.visuals().warn_fg_color)
                            } else {
                                ("Сохранено", ui.visuals().hyperlink_color)
                            };
                            ui.label(RichText::new(status).size(12.0).color(color))
                                .on_hover_text(tab.save_error.as_deref().unwrap_or("Ctrl+S"));
                            ui.label(RichText::new(&tab.key).size(12.0).weak());
                        });
                    }
                });
            });
    }

    fn sidebar(&mut self, ctx: &EguiContext, action: &mut Option<Action>) {
        egui::SidePanel::left("navigator")
            .default_width(260.0)
            .width_range(205.0..=365.0)
            .frame(panel_frame(ctx, 14))
            .show(ctx, |ui| {
                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Хранилище").size(17.0).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Обновить").on_hover_text("F5").clicked() {
                            *action = Some(Action::Refresh);
                        }
                    });
                });
                ui.add_space(9.0);
                ui.horizontal(|ui| {
                    if primary(ui, "+ Заметка").on_hover_text("Ctrl+N").clicked() {
                        *action = Some(Action::NewNote);
                    }
                    if ui.button("+ Папка").clicked() {
                        *action = Some(Action::NewFolder);
                    }
                });
                ui.add_space(9.0);
                let search = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .hint_text("Поиск по заметкам…")
                        .desired_width(f32::INFINITY)
                        .margin(egui::vec2(8.0, 7.0)),
                );
                if self.focus_search {
                    search.request_focus();
                    self.focus_search = false;
                }
                ui.add_space(6.0);
                let vault = self.vault.as_ref().expect("sidebar requires vault");
                if !self.query.trim().is_empty() {
                    let matches = vault.search(&self.query);
                    let can_open = search.has_focus() || search.lost_focus();
                    if can_open && ui.input(|input| input.key_pressed(Key::Enter)) {
                        if let Some((key, _)) = matches.first() {
                            *action = Some(Action::Open((*key).to_owned()));
                            self.focus_editor = true;
                        }
                    }
                    ui.label(RichText::new(format!("Найдено: {}", matches.len())).weak());
                    ScrollArea::vertical().id_salt("results").show_rows(
                        ui,
                        43.0,
                        matches.len(),
                        |ui, range| {
                            for &(key, sample) in &matches[range] {
                                ui.push_id(key, |ui| {
                                    if note_row(ui, key, self.active.as_deref() == Some(key))
                                        .clicked()
                                    {
                                        *action = Some(Action::Open(key.to_owned()));
                                    }
                                    let detail = sample.unwrap_or_else(|| parent(key));
                                    ui.add(
                                        egui::Label::new(RichText::new(detail).size(12.0).weak())
                                            .truncate(),
                                    );
                                });
                            }
                        },
                    );
                } else {
                    if tree_root(ui, self.folder.is_empty()).clicked() {
                        self.folder.clear();
                    }
                    ui.separator();
                    ScrollArea::vertical().id_salt("tree").show(ui, |ui| {
                        let tree = Tree::new(vault);
                        tree.show(ui, "", &mut self.folder, self.active.as_deref(), action);
                        if vault.notes.is_empty() && vault.folders.is_empty() {
                            ui.label(RichText::new("Папка пуста").weak());
                        }
                    });
                }
            });
    }

    fn inspector(&mut self, ctx: &EguiContext, action: &mut Option<Action>) {
        let Some(index) = self.tab_index() else {
            return;
        };
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let tab = &mut self.tabs[index];
        let key = tab.key.clone();
        let backlinks = vault.backlinks(&key);
        let note = &vault.notes[&key];
        let headings = &tab.preview().headings;
        egui::SidePanel::right("inspector")
            .default_width(224.0)
            .width_range(175.0..=320.0)
            .frame(panel_frame(ctx, 14))
            .show(ctx, |ui| {
                ScrollArea::vertical().show(ui, |ui| {
                    ui.label(RichText::new("О заметке").size(18.0).strong());
                    ui.add_space(13.0);

                    section(ui, "Оглавление", headings.len());
                    if headings.is_empty() {
                        ui.label(RichText::new("Без заголовков").weak());
                    }
                    for (i, heading) in headings.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add_space((heading.level.saturating_sub(1) * 9) as f32);
                            let label =
                                Button::new(RichText::new(&heading.label).size(13.0)).frame(false);
                            if ui.add(label).clicked() {
                                *action = Some(Action::Jump(i));
                            }
                        });
                    }
                    ui.add_space(13.0);
                    ui.separator();

                    section(ui, "Ссылки на заметку", backlinks.len());
                    if backlinks.is_empty() {
                        ui.label(RichText::new("Входящих ссылок пока нет").weak().size(13.0));
                    }
                    for source in backlinks {
                        if ui.link(title(source)).on_hover_text(source).clicked() {
                            *action = Some(Action::Open(source.to_owned()));
                        }
                    }
                    ui.add_space(13.0);
                    ui.separator();

                    section(ui, "Теги", note.tags.len());
                    if note.tags.is_empty() {
                        ui.label(RichText::new("Добавьте #тег в текст").weak().size(13.0));
                    }
                    ui.horizontal_wrapped(|ui| {
                        for tag in &note.tags {
                            if ui.small_button(format!("#{tag}")).clicked() {
                                *action = Some(Action::SearchTag(tag.clone()));
                            }
                        }
                    });
                });
            });
    }

    fn workspace(&mut self, ctx: &EguiContext, action: &mut Option<Action>) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.extreme_bg_color)
                    .inner_margin(egui::Margin::same(18)),
            )
            .show(ctx, |ui| {
                if self.vault.is_none() {
                    self.welcome(ui, action);
                    return;
                }
                ui.add_enabled_ui(self.scan.is_none(), |ui| {
                    self.tabs_bar(ui, action);
                    ui.add_space(8.0);
                    if self.mode == Mode::Graph {
                        self.graph_view(ui, action);
                    } else if let Some(index) = self.tab_index() {
                        self.document(ui, index, action);
                    } else {
                        ui.add_space(55.0);
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new("Откройте заметку").size(30.0).strong());
                            ui.add_space(7.0);
                            ui.label(
                                RichText::new("Выберите файл слева или создайте заметку.").weak(),
                            );
                            ui.add_space(12.0);
                            if primary(ui, "Создать заметку").clicked() {
                                *action = Some(Action::NewNote);
                            }
                        });
                    }
                });
            });
    }

    fn tabs_bar(&mut self, ui: &mut Ui, action: &mut Option<Action>) {
        ui.horizontal(|ui| {
            if ui
                .selectable_label(self.mode == Mode::Graph, "Граф")
                .on_hover_text("Ctrl+G")
                .clicked()
            {
                *action = Some(Action::ToggleGraph);
            }
            ui.separator();
            ScrollArea::horizontal()
                .id_salt("tabs")
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for tab in &self.tabs {
                            ui.push_id(&tab.key, |ui| {
                                let selected = self.active.as_deref() == Some(&tab.key)
                                    && self.mode != Mode::Graph;
                                let label = if tab.dirty_at.is_some() {
                                    format!("{} ·", title(&tab.key))
                                } else {
                                    title(&tab.key).to_owned()
                                };
                                let label = egui::Label::new(RichText::new(label).size(13.0))
                                    .truncate()
                                    .sense(egui::Sense::click());
                                let fill = if selected {
                                    ui.visuals().selection.bg_fill
                                } else {
                                    ui.visuals().faint_bg_color
                                };
                                egui::Frame::new()
                                    .fill(fill)
                                    .corner_radius(6)
                                    .inner_margin(egui::Margin::symmetric(8, 2))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let response = ui
                                                .add_sized([100.0, 21.0], label)
                                                .on_hover_text(&tab.key);
                                            if response.clicked() {
                                                *action = Some(Action::Open(tab.key.clone()));
                                            } else if response.middle_clicked() {
                                                *action = Some(Action::CloseTab(tab.key.clone()));
                                            }
                                            if ui
                                                .small_button("×")
                                                .on_hover_text("Закрыть вкладку")
                                                .clicked()
                                            {
                                                *action = Some(Action::CloseTab(tab.key.clone()));
                                            }
                                        });
                                    });
                            });
                        }
                    });
                });
        });
        ui.separator();
    }

    fn welcome(&self, ui: &mut Ui, action: &mut Option<Action>) {
        ui.add_space((ui.available_height() * 0.19).min(130.0));
        ui.vertical_centered(|ui| {
            mark(ui);
            ui.add_space(15.0);
            ui.label(
                RichText::new("Рабочее пространство заметок")
                    .size(35.0)
                    .strong(),
            );
            ui.add_space(9.0);
            ui.label(
                RichText::new("Откройте папку с Markdown-файлами или выберите пустую папку.")
                    .size(16.0)
                    .weak(),
            );
            ui.add_space(20.0);
            if ui
                .add_enabled(self.scan.is_none(), primary_button(ui, "Открыть папку"))
                .clicked()
            {
                *action = Some(Action::OpenVault);
            }
        });
    }

    fn document(&mut self, ui: &mut Ui, index: usize, action: &mut Option<Action>) {
        let key = self.tabs[index].key.clone();
        let breadcrumb = parent(&key).replace('/', "  ›  ");
        ui.label(
            RichText::new(if breadcrumb.is_empty() {
                "Корень хранилища".to_owned()
            } else {
                breadcrumb
            })
            .size(12.0)
            .weak(),
        );
        ui.label(RichText::new(title(&key)).size(34.0).strong());
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let mut mode = self.mode;
            ui.selectable_value(&mut mode, Mode::Editor, "Редактор");
            ui.selectable_value(&mut mode, Mode::Split, "Рядом");
            ui.selectable_value(&mut mode, Mode::Preview, "Просмотр");
            if mode != self.mode {
                self.switch_mode(mode);
            }
            ui.separator();
            if ui
                .selectable_label(!self.prefs.hide_context, "Сведения")
                .clicked()
            {
                self.prefs.hide_context = !self.prefs.hide_context;
            }
            ui.menu_button("Действия", |ui| {
                for (label, event) in [
                    ("Переименовать или переместить", Action::Rename),
                    ("В корзину", Action::Trash),
                ] {
                    if ui.button(label).clicked() {
                        *action = Some(event);
                        ui.close_menu();
                    }
                }
            });
        });
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(3.0);
        match self.mode {
            Mode::Editor => self.editor(ui, index),
            Mode::Preview => self.read(ui, index, action),
            Mode::Split => {
                if ui.available_width() >= 420.0 {
                    ui.columns(2, |cols| {
                        cols[0].label(RichText::new("Markdown").size(12.0).weak());
                        self.editor(&mut cols[0], index);
                        cols[1].label(RichText::new("Предпросмотр").size(12.0).weak());
                        self.read(&mut cols[1], index, action);
                    });
                } else {
                    self.read(ui, index, action);
                }
            }
            Mode::Graph => {}
        }
    }

    fn editor(&mut self, ui: &mut Ui, index: usize) {
        let tab = &mut self.tabs[index];
        let height = ui.available_height().max(85.0);
        let width = ui.available_width();
        let response = ScrollArea::vertical()
            .id_salt(("editor", &tab.key))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_sized(
                    [width - 7.0, height],
                    TextEdit::multiline(&mut tab.draft)
                        .id_salt(("markdown", &tab.key))
                        .font(TextStyle::Monospace)
                        .frame(false)
                        .desired_width(f32::INFINITY)
                        .hint_text("Начните писать…   [[Название заметки]] добавляет ссылку."),
                )
            })
            .inner;
        if self.focus_editor {
            response.request_focus();
            self.focus_editor = false;
        }
        if response.changed() {
            tab.dirty_at = Some(Instant::now());
            tab.save_error = None;
            tab.preview = None;
            ui.ctx().request_repaint_after(SAVE_DELAY);
        }
    }

    fn read(&mut self, ui: &mut Ui, index: usize, action: &mut Option<Action>) {
        let key = self.tabs[index].key.clone();
        let empty = self.tabs[index].draft.trim().is_empty();
        let jump = self.jump.take();
        let vault = self.vault.as_ref().expect("preview requires vault");
        let preview = self.tabs[index].preview();
        ScrollArea::both()
            .id_salt(("preview", &key))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(5.0);
                if empty {
                    ui.label(RichText::new("Заметка пуста").weak());
                }
                if let Some(dest) = preview.show(ui, vault, &key, jump) {
                    *action = Some(Action::Follow(dest));
                }
            });
    }

    fn graph_view(&mut self, ui: &mut Ui, action: &mut Option<Action>) {
        ui.horizontal(|ui| {
            ui.heading("Граф связей");
            ui.separator();
            let global = ui
                .selectable_value(&mut self.local_graph, false, "Хранилище")
                .changed();
            let local = ui
                .add_enabled_ui(self.active.is_some(), |ui| {
                    ui.selectable_value(&mut self.local_graph, true, "Вокруг заметки")
                        .changed()
                })
                .inner;
            if global || local {
                self.graph = None;
            }
        });
        ui.add_space(5.0);
        let vault = self.vault.as_ref().expect("graph requires vault");
        let active = self.active.as_deref();
        let graph = self
            .graph
            .get_or_insert_with(|| Graph::new(vault, active, self.local_graph && active.is_some()));
        if let Some(key) = graph.show(ui, active) {
            *action = Some(Action::Open(key));
        }
    }
}

impl eframe::App for Locus {
    fn update(&mut self, ctx: &EguiContext, _frame: &mut eframe::Frame) {
        self.finish_scan();
        if self.scan.is_none() {
            self.autosave(ctx);
        }
        if ctx.input(|input| input.viewport().close_requested()) && !self.close_allowed {
            if let Err(error) = self.save_all() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                let mut dialog = Dialog::new(DialogKind::Exit, String::new(), String::new());
                dialog.error = Some(format!("{error:#}"));
                self.dialog = Some(dialog);
            }
        }
        let mut action = if self.dialog.is_none() && self.scan.is_none() {
            self.shortcuts(ctx)
        } else {
            None
        };
        self.top(ctx, &mut action);
        self.status_bar(ctx);
        if self.vault.is_some() {
            self.sidebar(ctx, &mut action);
            if !self.prefs.hide_context
                && self.mode != Mode::Graph
                && (self.mode != Mode::Split || ctx.screen_rect().width() >= 1080.0)
            {
                self.inspector(ctx, &mut action);
            }
        }
        self.workspace(ctx, &mut action);
        if self.dialog.is_none() {
            if let Some(action) = action {
                if let Err(error) = self.action(action, ctx) {
                    self.status = Some(format!("{error:#}"));
                }
            }
        }
        self.show_dialog(ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.vault.is_some() {
            self.prefs.tabs = self.tabs.iter().map(|tab| tab.key.clone()).collect();
            self.prefs.active.clone_from(&self.active);
        }
        self.prefs.mode = self.mode;
        eframe::set_value(storage, PREFS_KEY, &self.prefs);
    }
}

struct Tree<'a> {
    directories: BTreeMap<&'a str, Vec<&'a str>>,
    documents: BTreeMap<&'a str, Vec<&'a str>>,
}

impl<'a> Tree<'a> {
    fn new(vault: &'a Vault) -> Self {
        let mut tree = Self {
            directories: BTreeMap::new(),
            documents: BTreeMap::new(),
        };
        for key in &vault.folders {
            tree.directories.entry(parent(key)).or_default().push(key);
        }
        for key in vault.notes.keys() {
            tree.documents.entry(parent(key)).or_default().push(key);
        }
        tree
    }

    fn show(
        &self,
        ui: &mut Ui,
        folder: &str,
        target: &mut String,
        active: Option<&str>,
        action: &mut Option<Action>,
    ) {
        if let Some(children) = self.directories.get(folder) {
            for &child in children {
                let name = child.rsplit('/').next().unwrap_or(child);
                let mut label = RichText::new(name).size(14.0);
                if child == target.as_str() {
                    label = label.strong().color(ui.visuals().hyperlink_color);
                }
                let row = egui::CollapsingHeader::new(label)
                    .id_salt(child)
                    .default_open(
                        target
                            .strip_prefix(child)
                            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/')),
                    )
                    .show(ui, |ui| self.show(ui, child, target, active, action));
                if row.header_response.on_hover_text(child).clicked() {
                    *target = child.to_owned();
                }
            }
        }
        if let Some(notes) = self.documents.get(folder) {
            for &key in notes {
                let response = note_row(ui, key, active == Some(key)).on_hover_text(key);
                if response.clicked() {
                    *action = Some(Action::Open(key.to_owned()));
                }
            }
        }
    }
}

fn note_row(ui: &mut Ui, key: &str, selected: bool) -> egui::Response {
    ui.add_sized(
        [ui.available_width(), 25.0],
        Button::new(RichText::new(format!("·  {}", title(key))).size(14.0))
            .selected(selected)
            .wrap_mode(egui::TextWrapMode::Truncate),
    )
}

fn tree_root(ui: &mut Ui, selected: bool) -> egui::Response {
    ui.selectable_label(selected, RichText::new("Корень хранилища").size(13.0))
}

fn section(ui: &mut Ui, heading: &str, count: usize) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(heading).size(14.0).strong());
        if count > 0 {
            ui.label(RichText::new(count.to_string()).size(12.0).weak());
        }
    });
    ui.add_space(3.0);
}

fn mark(ui: &mut Ui) {
    let (space, painter) = ui.allocate_painter(egui::vec2(31.0, 31.0), egui::Sense::hover());
    let accent = ui.visuals().hyperlink_color;
    let bg = ui.visuals().selection.bg_fill;
    painter.rect_filled(space.rect, 7.0, bg);
    let center = space.rect.center();
    let left = center + egui::vec2(-7.0, 5.0);
    let right = center + egui::vec2(7.0, 5.0);
    let top = center + egui::vec2(1.0, -7.0);
    for edge in [[left, top], [top, right], [right, left]] {
        painter.line_segment(edge, egui::Stroke::new(1.2_f32, accent));
    }
    for point in [left, right, top] {
        painter.circle_filled(point, 2.4, accent);
    }
}

fn panel_frame(ctx: &EguiContext, margin: i8) -> egui::Frame {
    egui::Frame::side_top_panel(&ctx.style()).inner_margin(egui::Margin::same(margin))
}

fn primary_button(ui: &Ui, label: &str) -> Button<'static> {
    Button::new(
        RichText::new(label.to_owned())
            .strong()
            .color(ui.visuals().hyperlink_color),
    )
    .fill(ui.visuals().selection.bg_fill)
    .min_size(egui::vec2(0.0, 29.0))
}

fn primary(ui: &mut Ui, label: &str) -> egui::Response {
    ui.add(primary_button(ui, label))
}

fn apply_theme(ctx: &EguiContext, light: bool) {
    ctx.set_theme(if light {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    });
    let mut style = egui::Style::default();
    let mut theme = if light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    let rgb = Color32::from_rgb;
    let (panel, paper, tint, border, accent, choice, fg, warning) = if light {
        (
            rgb(242, 245, 239),
            rgb(252, 253, 249),
            rgb(230, 238, 230),
            rgb(199, 215, 205),
            rgb(0, 104, 79),
            rgb(205, 235, 220),
            rgb(32, 48, 41),
            rgb(148, 77, 12),
        )
    } else {
        (
            rgb(28, 38, 36),
            rgb(20, 29, 27),
            rgb(35, 47, 43),
            rgb(61, 79, 72),
            rgb(136, 226, 190),
            rgb(38, 76, 62),
            rgb(230, 240, 233),
            rgb(250, 178, 112),
        )
    };
    theme.panel_fill = panel;
    theme.window_fill = panel;
    theme.extreme_bg_color = paper;
    theme.faint_bg_color = tint;
    theme.hyperlink_color = accent;
    theme.warn_fg_color = warning;
    theme.selection.bg_fill = choice;
    theme.selection.stroke.color = accent;
    theme.widgets.noninteractive.bg_stroke.color = border;
    theme.widgets.noninteractive.fg_stroke.color = fg;
    theme.widgets.inactive.bg_fill = tint;
    theme.widgets.inactive.weak_bg_fill = tint;
    theme.widgets.inactive.fg_stroke.color = fg;
    theme.widgets.hovered.bg_fill = choice;
    theme.widgets.hovered.weak_bg_fill = choice;
    theme.widgets.hovered.fg_stroke.color = fg;
    theme.widgets.active.fg_stroke.color = fg;
    theme.widgets.noninteractive.weak_bg_fill = panel;
    style.visuals = theme;
    style.spacing.item_spacing = egui::vec2(8.0, 7.0);
    style.spacing.button_padding = egui::vec2(9.0, 4.0);
    style
        .text_styles
        .insert(TextStyle::Monospace, FontId::monospace(15.0));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Heading, FontId::proportional(22.0));
    ctx.set_style(style);
}
