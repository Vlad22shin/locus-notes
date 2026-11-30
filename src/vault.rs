use anyhow::{Context, Result, bail, ensure};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use pulldown_cmark::{Event, Options, Parser, Tag};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::{ErrorKind, Write},
    ops::Range,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;
use walkdir::WalkDir;

static WIKI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?P<embed>!)?\[\[(?P<body>[^\[\]\r\n]+)\]\]").unwrap());
static TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^\p{L}\p{N}_/#-])#([\p{L}\p{N}_/-]+)").unwrap());
const WIKI_SCHEME: &str = "locus-wiki:";

pub fn markdown_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
}

pub fn markdown(source: &str) -> String {
    let protected: Vec<Range<usize>> = Parser::new_ext(source, markdown_options())
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Code(_) | Event::Html(_) | Event::InlineHtml(_) => Some(range),
            Event::Start(
                Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. } | Tag::MetadataBlock(_),
            ) => Some(range),
            _ => None,
        })
        .collect();
    let mut rewritten = String::new();
    let mut last = 0;
    let mut next_protected = 0;
    for capture in WIKI.captures_iter(source) {
        let span = capture.get(0).expect("entire match");
        while protected
            .get(next_protected)
            .is_some_and(|range| range.end <= span.start())
        {
            next_protected += 1;
        }
        let escapes = source[..span.start()]
            .as_bytes()
            .iter()
            .rev()
            .take_while(|&&byte| byte == b'\\')
            .count();
        if escapes % 2 == 1
            || protected
                .get(next_protected)
                .is_some_and(|range| range.start < span.end())
        {
            continue;
        }
        let body = &capture["body"];
        let (target, alias) = body.split_once('|').unwrap_or((body, body));
        let target = target.trim();
        if target.is_empty() {
            continue;
        }
        let embed = capture.name("embed").is_some();
        let image = embed && is_image_path(target);
        rewritten.push_str(&source[last..span.start()]);
        if image {
            rewritten.push('!');
        }
        rewritten.push('[');
        rewritten.push_str(&alias.trim().replace('\\', "\\\\").replace(']', "\\]"));
        rewritten.push_str("](");
        rewritten.push_str(WIKI_SCHEME);
        rewritten.push_str(&utf8_percent_encode(target, NON_ALPHANUMERIC).to_string());
        rewritten.push(')');
        last = span.end();
    }
    rewritten.push_str(&source[last..]);
    rewritten
}

pub fn is_image_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp"
            )
        })
}

#[derive(Clone, Debug)]
pub struct Destination {
    pub path: String,
    pub heading: Option<String>,
    pub wiki: bool,
}

impl Destination {
    pub fn parse(href: &str) -> Option<Self> {
        let (raw, wiki) = match href.strip_prefix(WIKI_SCHEME) {
            Some(target) => (percent_decode_str(target).decode_utf8().ok()?, true),
            None => {
                if href.contains(':') || href.starts_with("//") {
                    return None;
                }
                (std::borrow::Cow::Borrowed(href), false)
            }
        };
        let (path, heading) = raw
            .split_once('#')
            .map_or((raw.as_ref(), None), |(path, heading)| {
                (path, Some(heading))
            });
        let decode = |value: &str| {
            if wiki {
                value.to_owned()
            } else {
                percent_decode_str(value).decode_utf8_lossy().into_owned()
            }
        };
        let path = decode(path);
        if path.contains([':', '\0']) || path.starts_with("//") {
            return None;
        }
        Some(Self {
            path,
            heading: heading.filter(|heading| !heading.is_empty()).map(decode),
            wiki,
        })
    }

    fn is_note(&self) -> bool {
        self.path.is_empty()
            || Path::new(&self.path).extension().is_none()
            || self.path.to_ascii_lowercase().ends_with(".md")
            || (self.wiki && !is_image_path(&self.path))
    }
}

#[derive(Debug)]
pub struct Note {
    pub text: String,
    pub tags: BTreeSet<String>,
    pub links: Vec<Destination>,
    search_text: String,
}

impl Note {
    fn new(text: String) -> Self {
        let rendered = markdown(&text);
        let mut tags = BTreeSet::new();
        let mut links = Vec::new();
        let mut blocks = 0_u32;
        let mut visible = String::new();
        for event in Parser::new_ext(&rendered, markdown_options()) {
            match event {
                Event::Start(Tag::CodeBlock(_) | Tag::MetadataBlock(_)) => blocks += 1,
                Event::End(
                    pulldown_cmark::TagEnd::CodeBlock | pulldown_cmark::TagEnd::MetadataBlock(_),
                ) => {
                    blocks = blocks.saturating_sub(1);
                }
                Event::Start(Tag::Link { dest_url, .. }) => {
                    if let Some(target) = Destination::parse(&dest_url).filter(Destination::is_note)
                    {
                        links.push(target);
                    }
                }
                Event::Text(line) if blocks == 0 => visible.push_str(&line),
                Event::SoftBreak | Event::HardBreak | Event::End(_) if blocks == 0 => {
                    visible.push('\n')
                }
                _ => {}
            }
        }
        tags.extend(
            TAG.captures_iter(&visible)
                .map(|capture| capture[1].to_lowercase()),
        );
        if let Some(frontmatter) = frontmatter(&text) {
            collect_frontmatter_tags(frontmatter, &mut tags);
        }
        Self {
            search_text: text.to_lowercase(),
            text,
            tags,
            links,
        }
    }
}

fn frontmatter(text: &str) -> Option<&str> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (first, rest) = text.split_once('\n')?;
    if first.trim_end() != "---" {
        return None;
    }
    let mut end = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" || line.trim_end() == "..." {
            return Some(&rest[..end]);
        }
        end += line.len();
    }
    None
}

fn collect_frontmatter_tags(frontmatter: &str, tags: &mut BTreeSet<String>) {
    let mut list = false;
    for line in frontmatter.lines() {
        let trimmed = line.trim();
        let values = if let Some(values) = line.strip_prefix("tags:") {
            list = true;
            values
        } else if list {
            match trimmed.strip_prefix("- ") {
                Some(value) => value,
                None if trimmed.is_empty() => continue,
                None => {
                    list = false;
                    continue;
                }
            }
        } else {
            continue;
        };
        for tag in values.trim().trim_matches(['[', ']']).split(',') {
            let tag = tag.trim().trim_matches(['"', '\'']).trim_start_matches('#');
            if !tag.is_empty()
                && tag
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_/-".contains(c))
            {
                tags.insert(tag.to_lowercase());
            }
        }
    }
}

pub struct Vault {
    pub root: PathBuf,
    pub notes: BTreeMap<String, Note>,
    pub folders: BTreeSet<String>,
    pub skipped: usize,
    paths: HashMap<String, Vec<String>>,
    names: HashMap<String, Vec<String>>,
}

impl Vault {
    pub fn open(root: PathBuf) -> Result<Self> {
        let root = root.canonicalize().context("Не удалось открыть папку")?;
        ensure!(root.is_dir(), "Выберите папку с заметками");
        let mut vault = Self {
            root,
            notes: BTreeMap::new(),
            folders: BTreeSet::new(),
            skipped: 0,
            paths: HashMap::new(),
            names: HashMap::new(),
        };
        let entries = WalkDir::new(&vault.root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                entry.depth() == 0 || !entry.file_name().to_string_lossy().starts_with('.')
            });
        for entry in entries {
            let Ok(entry) = entry else {
                vault.skipped += 1;
                continue;
            };
            if entry.depth() == 0 || entry.path_is_symlink() {
                continue;
            }
            let key = entry
                .path()
                .strip_prefix(&vault.root)?
                .to_string_lossy()
                .replace('\\', "/");
            if entry.file_type().is_dir() {
                vault.folders.insert(key);
            } else if entry.file_type().is_file() && key.to_ascii_lowercase().ends_with(".md") {
                match fs::read_to_string(entry.path()) {
                    Ok(text) => vault.insert(key, text),
                    Err(_) => vault.skipped += 1,
                }
            }
        }
        Ok(vault)
    }

    fn insert(&mut self, key: String, text: String) {
        if !self.notes.contains_key(&key) {
            self.paths
                .entry(key.to_lowercase())
                .or_default()
                .push(key.clone());
            self.names
                .entry(title(&key).to_lowercase())
                .or_default()
                .push(key.clone());
        }
        self.notes.insert(key, Note::new(text));
    }

    fn remove(&mut self, key: &str) {
        self.notes.remove(key);
        for (index, lookup) in [
            (&mut self.paths, key.to_lowercase()),
            (&mut self.names, title(key).to_lowercase()),
        ] {
            if let Some(matches) = index.get_mut(&lookup) {
                matches.retain(|candidate| candidate != key);
                if matches.is_empty() {
                    index.remove(&lookup);
                }
            }
        }
    }

    pub fn label(&self) -> String {
        self.root.file_name().map_or_else(
            || self.root.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    pub fn resolve(&self, source: &str, target: &Destination) -> Option<&str> {
        if !target.is_note() {
            return None;
        }
        if target.path.is_empty() {
            return self
                .notes
                .get_key_value(source)
                .map(|(key, _)| key.as_str());
        }
        let target_path = target.path.replace('\\', "/");
        let to_key = |path: String| {
            if path.to_ascii_lowercase().ends_with(".md") {
                path
            } else {
                format!("{path}.md")
            }
        };
        let lookup = |path: &str| {
            self.notes
                .get_key_value(path)
                .map(|(key, _)| key.as_str())
                .or_else(|| {
                    self.paths
                        .get(&path.to_lowercase())
                        .filter(|matches| matches.len() == 1)
                        .map(|matches| matches[0].as_str())
                })
        };
        let rooted = target_path.starts_with('/');
        let explicitly_relative = target_path.starts_with("./") || target_path.starts_with("../");
        let relative =
            || normalize(parent(source), &target_path).and_then(|key| lookup(&to_key(key)));
        let from_root = || normalize("", &target_path).and_then(|key| lookup(&to_key(key)));
        if rooted {
            return from_root();
        }
        if explicitly_relative || !target.wiki {
            return relative();
        }
        if target_path.contains('/') {
            return from_root().or_else(relative);
        }
        relative().or_else(from_root).or_else(|| {
            self.names
                .get(&title(&target_path).to_lowercase())
                .filter(|matches| matches.len() == 1)
                .map(|matches| matches[0].as_str())
        })
    }

    pub fn backlinks(&self, key: &str) -> Vec<&str> {
        self.notes
            .iter()
            .filter_map(|(source, note)| {
                (source != key
                    && note
                        .links
                        .iter()
                        .any(|target| self.resolve(source, target) == Some(key)))
                .then_some(source.as_str())
            })
            .collect()
    }

    pub fn search(&self, query: &str) -> Vec<(&str, Option<&str>)> {
        let query = query.to_lowercase();
        let terms: Vec<&str> = query.split_whitespace().collect();
        self.notes
            .iter()
            .filter_map(|(key, note)| {
                let name = key.to_lowercase();
                let matches = |term: &&str| {
                    term.strip_prefix("tag:").map_or_else(
                        || name.contains(term) || note.search_text.contains(term),
                        |tag| {
                            let tag = tag.trim_start_matches('#');
                            note.tags.iter().any(|candidate| {
                                candidate == tag
                                    || candidate
                                        .strip_prefix(tag)
                                        .is_some_and(|suffix| suffix.starts_with('/'))
                            })
                        },
                    )
                };
                if !terms.iter().all(matches) {
                    return None;
                }
                let sample = note
                    .text
                    .lines()
                    .find(|line| {
                        let lower = line.to_lowercase();
                        terms
                            .iter()
                            .any(|term| !term.starts_with("tag:") && lower.contains(term))
                    })
                    .map(str::trim)
                    .filter(|line| !line.is_empty());
                Some((key.as_str(), sample))
            })
            .collect()
    }

    pub fn image(&self, source: &str, dest: &Destination) -> Option<PathBuf> {
        if !is_image_path(&dest.path) {
            return None;
        }
        let raw = dest.path.replace('\\', "/");
        let root_first = dest.wiki && raw.contains('/') && !raw.starts_with('.');
        let relative = (!raw.starts_with('/'))
            .then(|| normalize(parent(source), &raw))
            .flatten();
        let root = normalize("", &raw).filter(|_| dest.wiki || raw.starts_with('/'));
        let candidates = if root_first {
            [root, relative]
        } else {
            [relative, root]
        };
        candidates
            .into_iter()
            .flatten()
            .find_map(|key| {
                let file = self.root.join(key).canonicalize().ok()?;
                (file.starts_with(&self.root) && file.is_file()).then_some(file)
            })
            .or_else(|| {
                if dest.wiki && !raw.contains('/') {
                    let mut unique = None;
                    for folder in &self.folders {
                        let path = self.root.join(folder).join(&raw);
                        if path.is_file() {
                            if unique.is_some() {
                                return None;
                            }
                            unique = path
                                .canonicalize()
                                .ok()
                                .filter(|file| file.starts_with(&self.root));
                        }
                    }
                    unique
                } else {
                    None
                }
            })
    }

    fn location(&self, key: &str) -> Result<PathBuf> {
        ensure!(
            normalize("", key).as_deref() == Some(key) && !key.is_empty(),
            "Некорректный путь"
        );
        let parent = self.root.join(parent(key)).canonicalize()?;
        ensure!(
            parent.starts_with(&self.root),
            "Путь находится за пределами хранилища"
        );
        let name = key.rsplit('/').next().context("Пустое имя файла")?;
        let path = parent.join(name);
        if let Ok(existing) = path.symlink_metadata() {
            ensure!(!existing.file_type().is_symlink(), "Символическая ссылка");
            ensure!(
                path.canonicalize()?.starts_with(&self.root),
                "Путь находится за пределами хранилища"
            );
        }
        Ok(path)
    }

    pub fn create(&mut self, folder: &str, name: &str, text: &str) -> Result<String> {
        let name = name.trim();
        valid_name(name)?;
        let stem = title(name);
        valid_name(stem)?;
        let key = join(folder, &format!("{stem}.md"));
        write_atomic(&self.location(&key)?, text, false)
            .with_context(|| format!("Не удалось создать {key}"))?;
        self.insert(key.clone(), text.to_owned());
        Ok(key)
    }

    pub fn create_folder(&mut self, folder: &str, name: &str) -> Result<String> {
        let name = name.trim();
        valid_name(name)?;
        let key = join(folder, name);
        fs::create_dir(self.location(&key)?)
            .with_context(|| format!("Не удалось создать папку {key}"))?;
        self.folders.insert(key.clone());
        Ok(key)
    }

    fn ensure_current(&self, key: &str, file: &Path) -> Result<()> {
        let note = self
            .notes
            .get(key)
            .with_context(|| format!("Заметка отсутствует в индексе: {key}"))?;
        ensure!(
            fs::read_to_string(file)? == note.text,
            "Файл изменён другой программой. Скопируйте свои правки и обновите хранилище"
        );
        Ok(())
    }

    pub fn save(&mut self, key: &str, text: &str) -> Result<()> {
        let path = self.location(key)?;
        self.ensure_current(key, &path)?;
        write_atomic(&path, text, true).with_context(|| format!("Не удалось сохранить {key}"))?;
        self.insert(key.to_owned(), text.to_owned());
        Ok(())
    }

    pub fn rename(&mut self, key: &str, folder: &str, name: &str) -> Result<String> {
        let name = name.trim();
        valid_name(name)?;
        let stem = title(name);
        valid_name(stem)?;
        let new_key = join(folder, &format!("{stem}.md"));
        if new_key == key {
            return Ok(new_key);
        }
        let from = self.location(key)?;
        self.ensure_current(key, &from)?;
        let to = self.location(&new_key)?;
        let text = self.notes[key].text.clone();
        if to.exists()
            && key.to_lowercase() == new_key.to_lowercase()
            && from.canonicalize()? == to.canonicalize()?
        {
            fs::rename(&from, &to)?;
        } else {
            move_noclobber(&from, &to)?;
        }
        self.remove(key);
        self.insert(new_key.clone(), text);
        Ok(new_key)
    }

    pub fn trash(&mut self, key: &str) -> Result<()> {
        let file = self.location(key)?;
        self.ensure_current(key, &file)?;
        let bin = self.root.join(".locus-trash");
        match fs::create_dir(&bin) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let bin = bin.canonicalize()?;
        ensure!(
            bin.starts_with(&self.root),
            "Корзина находится за пределами хранилища"
        );
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let basename = key.rsplit('/').next().context("Пустое имя файла")?;
        let item = bin.join(stamp.to_string());
        fs::create_dir(&item)?;
        if let Err(error) = move_noclobber(&file, &item.join(basename)) {
            let _ = fs::remove_dir(&item);
            return Err(error);
        }
        self.remove(key);
        Ok(())
    }
}

#[cfg(windows)]
fn move_noclobber(from: &Path, to: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let source = wide(from);
    let destination = wide(to);
    // Both paths are absolute and null-terminated. Zero flags preserve an existing destination.
    let moved = unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) };
    if moved == 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("Не удалось переместить в {}", to.display()));
    }
    Ok(())
}

#[cfg(not(windows))]
fn move_noclobber(from: &Path, to: &Path) -> Result<()> {
    // A hard link reserves the new name without replacing a competing file.
    fs::hard_link(from, to)
        .with_context(|| format!("Не удалось переместить в {}", to.display()))?;
    if let Err(error) = fs::remove_file(from) {
        let _ = fs::remove_file(to);
        return Err(error.into());
    }
    Ok(())
}

pub fn write_atomic(path: &Path, text: &str, replace: bool) -> Result<()> {
    let mut temp = NamedTempFile::new_in(path.parent().context("Не найдена папка")?)?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    if replace {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
}

pub fn title(key: &str) -> &str {
    let name = key.rsplit('/').next().unwrap_or(key);
    if name.to_ascii_lowercase().ends_with(".md") {
        &name[..name.len() - 3]
    } else {
        name
    }
}

pub fn parent(key: &str) -> &str {
    key.rsplit_once('/').map_or("", |(parent, _)| parent)
}

pub fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

fn valid_name(name: &str) -> Result<()> {
    let reserved = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        reserved.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        reserved.strip_prefix(prefix).is_some_and(|number| {
            matches!(
                number,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    if name.is_empty()
        || name.starts_with('.')
        || name.ends_with(['.', ' '])
        || device
        || name
            .chars()
            .any(|ch| ch.is_control() || "<>:\"/\\|?*".contains(ch))
    {
        bail!("Введите допустимое имя файла Windows");
    }
    Ok(())
}

fn normalize(base: &str, raw: &str) -> Option<String> {
    let mut parts: Vec<&str> = if raw.starts_with('/') || base.is_empty() {
        Vec::new()
    } else {
        base.split('/').collect()
    };
    for part in Path::new(raw.trim_start_matches('/')).components() {
        match part {
            Component::Normal(name) => parts.push(name.to_str()?),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_wiki_and_standard_links() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("Проект"))?;
        fs::write(
            dir.path().join("Старт.md"),
            "# Старт\n[[Проект/План#Этап|План]]",
        )?;
        fs::write(
            dir.path().join("Проект/План.md"),
            "[назад](../%D0%A1%D1%82%D0%B0%D1%80%D1%82.md)\n #idea/dev",
        )?;
        let vault = Vault::open(dir.path().into())?;
        let link = &vault.notes["Старт.md"].links[0];
        assert_eq!(link.heading.as_deref(), Some("Этап"));
        assert_eq!(vault.resolve("Старт.md", link), Some("Проект/План.md"));
        assert_eq!(vault.backlinks("Старт.md"), vec!["Проект/План.md"]);
        assert_eq!(vault.search("tag:idea ПЛАН")[0].0, "Проект/План.md");
        Ok(())
    }

    #[test]
    fn code_and_escaped_links_stay_literal() {
        let input = "`[[literal]]`\n\n```\n[[code]]\n```\n\n\\[[escaped]] [[target|name]]";
        let note = Note::new(input.to_owned());
        assert_eq!(note.links.len(), 1);
        assert_eq!(note.links[0].path, "target");
    }

    #[test]
    fn rejects_external_changes_and_existing_names() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut vault = Vault::open(dir.path().into())?;
        let key = vault.create("", "План.md", "Старый текст")?;
        assert!(vault.create("", "План", "Другой текст").is_err());
        fs::write(dir.path().join(&key), "Внешнее изменение")?;
        assert!(vault.save(&key, "Новый текст").is_err());
        assert_eq!(
            fs::read_to_string(dir.path().join(key))?,
            "Внешнее изменение"
        );
        Ok(())
    }

    #[test]
    fn validates_windows_paths_and_trashes_without_deleting_contents() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut vault = Vault::open(dir.path().into())?;
        assert!(vault.create("", "../outside", "").is_err());
        assert!(vault.create("", "NUL.md", "").is_err());
        let folder = vault.create_folder("", "Проект")?;
        let key = vault.create(&folder, "План", "Заметка")?;
        let renamed = vault.rename(&key, "", "Работа")?;
        assert!(!dir.path().join(key).exists());
        vault.trash(&renamed)?;
        let trash_entry = fs::read_dir(dir.path().join(".locus-trash"))?
            .next()
            .unwrap()?
            .path();
        assert_eq!(
            fs::read_to_string(trash_entry.join("Работа.md"))?,
            "Заметка"
        );
        assert!(vault.notes.is_empty());
        Ok(())
    }
}
