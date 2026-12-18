use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::translate::{Service, Translator};
use crate::workbench::{ApiError, Options, Workbench};

const SCHEMA: u32 = 1;
const PLUGIN_ID: &str = "pdf-translator@hermeneuein.app";
const PLUGIN_XPI_NAME: &str = "pdf-translator@hermeneuein.app.xpi";
const BUNDLED_XPI: &[u8] = include_bytes!("../dist/pdf-translator-zotero.xpi");

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ZoteroItemInfo {
    pub lib_key: String,
    pub item_key: String,
    #[serde(default)]
    pub parent_key: Option<String>,
    pub title: String,
    #[serde(default)]
    pub creators: String,
    #[serde(default)]
    pub year: String,
    #[serde(default)]
    pub journal: String,
    #[serde(default)]
    pub file_name: String,
    pub path: String,
    #[serde(default)]
    pub md5: Option<String>,
    #[serde(default)]
    pub collections: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ZoteroCollection {
    pub id: i64,
    pub name: String,
    pub parent_id: Option<i64>,
    pub full_path: String,
    pub count: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ZoteroSentence {
    pub p: u32,
    pub t: String,
    #[serde(default)]
    pub r: Vec<[f64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ZoteroParagraph {
    pub p: u32,
    pub k: String,
    pub a: usize,
    pub b: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ZoteroAnnotation {
    pub id: String,
    pub sid: usize,
    pub color: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub starred: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ZoteroDoc {
    pub schema: u32,
    pub app: String,
    pub source: ZoteroItemInfo,
    pub lang: DocLang,
    pub options: DocOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub pages: u32,
    #[serde(default)]
    pub page_sizes: Vec<[f64; 2]>,
    pub paragraphs: Vec<ZoteroParagraph>,
    pub sentences: Vec<ZoteroSentence>,
    #[serde(default)]
    pub annotations: Vec<ZoteroAnnotation>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct DocLang {
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct DocOptions {
    #[serde(default = "default_true")]
    pub skip_references: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct IndexEntry {
    pub folder: String,
    pub lib_key: String,
    pub item_key: String,
    #[serde(default)]
    pub parent_key: Option<String>,
    pub title: String,
    #[serde(default)]
    pub creators: String,
    #[serde(default)]
    pub year: String,
    #[serde(default)]
    pub file_name: String,
    pub source_path: String,
    #[serde(default)]
    pub md5: Option<String>,
    pub pages: u32,
    pub target_lang: String,
    pub status: String,
    pub done: usize,
    pub total: usize,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct LibraryIndex {
    schema: u32,
    app: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    entries: BTreeMap<String, IndexEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ZoteroJobState {
    pub lib_key: String,
    pub running: bool,
    pub cancelled: bool,
    pub error: Option<String>,
    pub done: usize,
    pub total: usize,
    pub failed: usize,
    pub service: String,
}

struct ActiveJob {
    state: ZoteroJobState,
    flag: Arc<AtomicBool>,
}

pub(crate) struct ZoteroManager {
    data_dir: PathBuf,
    inner: Mutex<ZoteroState>,
}

struct ZoteroState {
    pending: Option<ZoteroItemInfo>,
    jobs: HashMap<String, ActiveJob>,
    known_items: HashMap<String, ZoteroItemInfo>,
}

impl ZoteroManager {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            inner: Mutex::new(ZoteroState {
                pending: None,
                jobs: HashMap::new(),
                known_items: HashMap::new(),
            }),
        }
    }

    pub(crate) fn shutdown(&self) {
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for job in state.jobs.values() {
            job.flag.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn storage_dir(&self, custom: Option<&str>) -> PathBuf {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        if let Some(dir) = custom.map(str::trim).filter(|s| !s.is_empty()) {
            if dir == "~" {
                return home;
            }
            if let Some(rest) = dir.strip_prefix("~/") {
                return home.join(rest);
            }
            return PathBuf::from(dir);
        }
        home.join("Documents/PDF Translator/Zotero")
    }

    fn cache_dir(&self, dir: &Path) -> PathBuf {
        dir.join(".cache")
    }

    fn export_md_dir(&self, dir: &Path) -> PathBuf {
        dir.join("01_双语对照导出")
    }

    fn export_pdf_dir(&self, dir: &Path) -> PathBuf {
        dir.join("02_原排版PDF导出")
    }

    fn ensure_storage(&self, dir: &Path) -> Result<(), String> {
        let cache = self.cache_dir(dir);
        fs::create_dir_all(cache.join("items"))
            .map_err(|e| format!("无法创建译文缓存目录：{e}"))?;
        fs::create_dir_all(self.export_md_dir(dir))
            .map_err(|e| format!("无法创建导出目录：{e}"))?;
        fs::create_dir_all(self.export_pdf_dir(dir))
            .map_err(|e| format!("无法创建 PDF 导出目录：{e}"))?;

        // Seamlessly migrate legacy visible library.json & items/ into hidden .cache/
        let legacy_index = dir.join("library.json");
        let new_index = cache.join("library.json");
        if legacy_index.is_file() && !new_index.exists() {
            let _ = fs::rename(&legacy_index, &new_index);
        }
        let legacy_items = dir.join("items");
        if legacy_items.is_dir() {
            if let Ok(entries) = fs::read_dir(&legacy_items) {
                for entry in entries.flatten() {
                    let dst = cache.join("items").join(entry.file_name());
                    if !dst.exists() {
                        let _ = fs::rename(entry.path(), &dst);
                    }
                }
            }
            let _ = fs::remove_dir_all(&legacy_items);
        }
        let _ = fs::remove_file(dir.join("README.txt"));

        let readme = dir.join("目录说明.txt");
        if !readme.exists() {
            let _ = fs::write(
                readme,
                "PDF Translator · 译文输出目录\n\n\
                 01_双语对照导出/   导出的中英双语 Markdown 阅读文档\n\
                 02_原排版PDF导出/  导出的原排版译文与双语对照 PDF\n\n\
                 注：软件内部用于保持 Zotero 关联与句级对照的索引缓存已自动收纳于隐藏目录 .cache/ 中，不会干扰日常整理，也绝不会修改你的 Zotero 文献库。\n",
            );
        }
        Ok(())
    }

    fn load_index(&self, dir: &Path) -> LibraryIndex {
        let _ = self.ensure_storage(dir);
        let cache = self.cache_dir(dir);
        let path = cache.join("library.json");
        if let Ok(bytes) = fs::read(&path) {
            if let Ok(index) = serde_json::from_slice::<LibraryIndex>(&bytes) {
                if index.schema == SCHEMA {
                    return index;
                }
            }
        }
        // Rebuild from .cache/items/*/translation.json if index is missing or corrupt
        let mut index = LibraryIndex {
            schema: SCHEMA,
            app: "PDF Translator".into(),
            updated_at: now_iso(),
            entries: BTreeMap::new(),
        };
        if let Ok(read_dir) = fs::read_dir(cache.join("items")) {
            for entry in read_dir.flatten() {
                let doc_path = entry.path().join("translation.json");
                if let Ok(bytes) = fs::read(&doc_path) {
                    if let Ok(doc) = serde_json::from_slice::<ZoteroDoc>(&bytes) {
                        if let Some(folder) = entry.file_name().to_str() {
                            let item = entry_from_doc(&doc, folder.to_owned());
                            index.entries.insert(doc.source.lib_key.clone(), item);
                        }
                    }
                }
            }
        }
        let _ = self.write_index(dir, &mut index);
        index
    }

    fn write_index(&self, dir: &Path, index: &mut LibraryIndex) -> Result<(), String> {
        self.ensure_storage(dir)?;
        let cache = self.cache_dir(dir);
        index.schema = SCHEMA;
        index.app = "PDF Translator".into();
        index.updated_at = now_iso();
        let path = cache.join("library.json");
        let tmp = cache.join("library.json.tmp");
        let bytes = serde_json::to_vec_pretty(index).map_err(|e| e.to_string())?;
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn load_doc(&self, dir: &Path, lib_key: &str, md5: Option<&str>) -> Option<(ZoteroDoc, IndexEntry)> {
        let index = self.load_index(dir);
        let entry = index.entries.get(lib_key).cloned().or_else(|| {
            let hash = md5?;
            index
                .entries
                .values()
                .find(|e| e.md5.as_deref() == Some(hash))
                .cloned()
        })?;
        let doc_path = self.cache_dir(dir).join("items").join(&entry.folder).join("translation.json");
        let bytes = fs::read(doc_path).ok()?;
        let doc = serde_json::from_slice::<ZoteroDoc>(&bytes).ok()?;
        Some((doc, entry))
    }

    fn save_doc(&self, dir: &Path, doc: &mut ZoteroDoc) -> Result<IndexEntry, String> {
        self.ensure_storage(dir)?;
        let mut index = self.load_index(dir);
        let folder = index
            .entries
            .get(&doc.source.lib_key)
            .map(|e| e.folder.clone())
            .unwrap_or_else(|| format!("{} - {}", doc.source.item_key, slug(&doc.source.title, 48)));
        let item_dir = self.cache_dir(dir).join("items").join(&folder);
        fs::create_dir_all(&item_dir).map_err(|e| e.to_string())?;
        doc.updated_at = now_iso();
        let path = item_dir.join("translation.json");
        let tmp = item_dir.join("translation.json.tmp");
        let bytes = serde_json::to_vec(doc).map_err(|e| e.to_string())?;
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        let entry = entry_from_doc(doc, folder);
        index.entries.insert(doc.source.lib_key.clone(), entry.clone());
        self.write_index(dir, &mut index)?;
        Ok(entry)
    }

    fn take_pending(&self) -> Option<ZoteroItemInfo> {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = state.pending.take() {
            state.known_items.insert(item.lib_key.clone(), item.clone());
            return Some(item);
        }
        // Check pending_zotero.json written by the Zotero bridge when app wasn't running
        let pending_file = self.data_dir.join("pending_zotero.json");
        if pending_file.is_file() {
            let item = fs::read(&pending_file)
                .ok()
                .and_then(|b| serde_json::from_slice::<ZoteroItemInfo>(&b).ok());
            let _ = fs::remove_file(&pending_file);
            if let Some(item) = item {
                state.known_items.insert(item.lib_key.clone(), item.clone());
                return Some(item);
            }
        }
        None
    }

    fn set_pending(&self, item: ZoteroItemInfo) {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.known_items.insert(item.lib_key.clone(), item.clone());
        state.pending = Some(item);
    }

    fn resolve_item(&self, dir: &Path, lib_key: &str) -> Option<ZoteroItemInfo> {
        if let Some(item) = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .known_items
            .get(lib_key)
            .cloned()
        {
            return Some(item);
        }
        // Check Zotero library scan
        if let Some((_, items, _)) = scan_zotero_library() {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            for it in &items {
                st.known_items.insert(it.lib_key.clone(), it.clone());
            }
            if let Some(found) = items.into_iter().find(|it| it.lib_key == lib_key) {
                return Some(found);
            }
        }
        // Fallback to index entry
        let index = self.load_index(dir);
        index.entries.get(lib_key).map(|e| ZoteroItemInfo {
            lib_key: e.lib_key.clone(),
            item_key: e.item_key.clone(),
            parent_key: e.parent_key.clone(),
            title: e.title.clone(),
            creators: e.creators.clone(),
            year: e.year.clone(),
            journal: String::new(),
            file_name: e.file_name.clone(),
            path: e.source_path.clone(),
            md5: e.md5.clone(),
            collections: Vec::new(),
        })
    }
}

fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

fn slug(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed: String = collapsed.chars().take(max).collect();
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        "untitled".into()
    } else {
        trimmed.into()
    }
}

fn file_md5(path: &Path) -> Option<String> {
    let out = Command::new("/sbin/md5").arg("-q").arg(path).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn translatable(p: &ZoteroParagraph, skip_refs: bool) -> bool {
    if p.k == "other" {
        return false;
    }
    if p.k == "reference" && skip_refs {
        return false;
    }
    true
}

/// Detect whether a top-of-page-1 paragraph is purely an author byline
/// (e.g. "Jian Maa, Runxin Yua, Tianyu Tanga and Xiaolian Lib") so it is kept
/// untranslated instead of mangled into phonetic Chinese names.
fn is_author_byline_paragraph(doc: &ZoteroDoc, para_idx: usize, p: &ZoteroParagraph) -> bool {
    if p.p != 1 || para_idx > 6 {
        return false;
    }
    let end = p.b.min(doc.sentences.len());
    let start = p.a.min(end);
    if start >= end {
        return false;
    }
    let text = doc.sentences[start..end]
        .iter()
        .map(|s| s.t.trim())
        .collect::<Vec<_>>()
        .join(" ");
    let text = text.trim();
    if text.len() < 4 || text.len() > 260 {
        return false;
    }
    // Exclude the title itself or obvious section headings / affiliations / prose sentences.
    if text.eq_ignore_ascii_case(doc.source.title.trim()) {
        return false;
    }
    if text.ends_with('.') || text.ends_with('?') || text.ends_with('!') || text.contains(':') {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    for non_author in [
        "abstract",
        "introduction",
        "keywords",
        "university",
        "college",
        "institute",
        "department",
        "school of",
        "laboratory",
        "china",
        "usa",
    ] {
        if lower.contains(non_author) {
            return false;
        }
    }

    // Check against Zotero metadata creators (surnames like "Ma, Tang").
    let creator_tokens: Vec<String> = doc
        .source
        .creators
        .split(|c: char| !c.is_alphabetic())
        .map(|w| w.trim().to_ascii_lowercase())
        .filter(|w| w.len() >= 2)
        .collect();
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '·' | '•' | '*' | '†' | '‡' | '∗'))
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() < 2 || words.len() > 32 {
        return false;
    }
    if !creator_tokens.is_empty() {
        let matched = creator_tokens
            .iter()
            .filter(|surname| {
                words.iter().any(|w| {
                    let wl = w.trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, 'a'..='f')).to_ascii_lowercase();
                    let raw_l = w.to_ascii_lowercase();
                    raw_l == **surname || wl == **surname
                })
            })
            .count();
        if matched >= 2 || (creator_tokens.len() == 1 && matched == 1 && words.len() <= 6) {
            return true;
        }
    }

    // Fallback structural check: comma/and-separated capitalized name list with no lowercase prose verbs.
    let has_separator = text.contains(',') || lower.contains(" and ") || text.contains('&');
    if !has_separator {
        return false;
    }
    let name_like_words = words
        .iter()
        .filter(|w| {
            let wl = w.to_ascii_lowercase();
            wl == "and"
                || wl == "&"
                || w.chars().next().is_some_and(|c| c.is_uppercase())
                || w.chars().all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f' | '.'))
        })
        .count();
    name_like_words * 10 >= words.len() * 9
}

fn build_paper_context(doc: &ZoteroDoc) -> String {
    let mut lines = Vec::new();
    let title = doc.source.title.trim();
    if !title.is_empty() {
        lines.push(format!("- Title: {title}"));
    }
    let creators = doc.source.creators.trim();
    if !creators.is_empty() {
        lines.push(format!("- Authors (do NOT translate person names): {creators}"));
    }
    // Find the abstract or first substantial body paragraph on page 1 for domain comprehension.
    let mut abstract_excerpt = String::new();
    for (idx, p) in doc.paragraphs.iter().enumerate() {
        if p.p > 2 || p.k != "body" || is_author_byline_paragraph(doc, idx, p) {
            continue;
        }
        let end = p.b.min(doc.sentences.len());
        let start = p.a.min(end);
        let para_text = doc.sentences[start..end]
            .iter()
            .map(|s| s.t.trim())
            .collect::<Vec<_>>()
            .join(" ");
        let trimmed = para_text.trim();
        if trimmed.len() < 120 {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("keywords") || lower.contains("university") && trimmed.len() < 240 {
            continue;
        }
        abstract_excerpt = trimmed.chars().take(800).collect();
        break;
    }
    if !abstract_excerpt.is_empty() {
        lines.push(format!("- Abstract/Opening excerpt: {abstract_excerpt}"));
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "Paper background (for domain comprehension ONLY — DO NOT translate or repeat this background):\n{}",
        lines.join("\n")
    )
}

fn paragraph_text(doc: &ZoteroDoc, p: &ZoteroParagraph) -> String {
    let end = p.b.min(doc.sentences.len());
    let start = p.a.min(end);
    doc.sentences[start..end]
        .iter()
        .map(|s| s.t.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn should_skip_paragraph(doc: &ZoteroDoc, para_idx: usize, p: &ZoteroParagraph) -> bool {
    if !translatable(p, doc.options.skip_references) {
        return true;
    }
    if is_author_byline_paragraph(doc, para_idx, p) {
        return true;
    }
    let text = paragraph_text(doc, p);
    crate::math_unicode::is_standalone_formula(&text)
}

fn build_preceding_context(doc: &ZoteroDoc, para_idx: usize) -> Option<String> {
    if para_idx == 0 {
        return None;
    }
    // Look back at the closest non-"other" preceding paragraph (within 2 paragraphs)
    // to provide continuity for cross-page splits, pronouns, and local abbreviations.
    for prev_idx in (para_idx.saturating_sub(2)..para_idx).rev() {
        let prev = &doc.paragraphs[prev_idx];
        if prev.k == "other" || is_author_byline_paragraph(doc, prev_idx, prev) {
            continue;
        }
        let end = prev.b.min(doc.sentences.len());
        let start = prev.a.min(end);
        if start >= end {
            continue;
        }
        let last_src = doc.sentences[end - 1].t.trim();
        if last_src.is_empty() {
            continue;
        }
        let src_tail: String = last_src
            .chars()
            .rev()
            .take(220)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if let Some(last_zh) = doc.sentences[end - 1]
            .z
            .as_deref()
            .map(str::trim)
            .filter(|z| !z.is_empty())
        {
            let zh_tail: String = last_zh
                .chars()
                .rev()
                .take(180)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            return Some(format!("Previous sentence: {src_tail}\nPrevious translation: {zh_tail}"));
        }
        return Some(format!("Previous sentence: {src_tail}"));
    }
    None
}

fn doc_stats(doc: &ZoteroDoc) -> (usize, usize, usize, String) {
    let mut total = 0usize;
    let mut done = 0usize;
    let mut failed = 0usize;
    for (idx, p) in doc.paragraphs.iter().enumerate() {
        if should_skip_paragraph(doc, idx, p) {
            continue;
        }
        let end = p.b.min(doc.sentences.len());
        for s in &doc.sentences[p.a.min(end)..end] {
            total += 1;
            if s.z.as_deref().is_some_and(|z| !z.is_empty()) {
                done += 1;
            } else if s.e.is_some() {
                failed += 1;
            }
        }
    }
    let status = if total > 0 && done >= total {
        "complete"
    } else if done > 0 {
        "partial"
    } else {
        "new"
    };
    (done, total, failed, status.into())
}

fn entry_from_doc(doc: &ZoteroDoc, folder: String) -> IndexEntry {
    let (done, total, _, status) = doc_stats(doc);
    IndexEntry {
        folder,
        lib_key: doc.source.lib_key.clone(),
        item_key: doc.source.item_key.clone(),
        parent_key: doc.source.parent_key.clone(),
        title: doc.source.title.clone(),
        creators: doc.source.creators.clone(),
        year: doc.source.year.clone(),
        file_name: doc.source.file_name.clone(),
        source_path: doc.source.path.clone(),
        md5: doc.source.md5.clone(),
        pages: doc.pages,
        target_lang: doc.lang.to.clone(),
        status,
        done,
        total,
        created_at: doc.created_at.clone(),
        updated_at: doc.updated_at.clone(),
    }
}

/* ─────────────────────────── Read-Only Zotero Library Discovery ─────────────────────────── */

fn detect_zotero_data_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let profiles_dir = home.join("Library/Application Support/Zotero/Profiles");
    if let Ok(entries) = fs::read_dir(&profiles_dir) {
        for entry in entries.flatten() {
            let prefs = entry.path().join("prefs.js");
            if let Ok(content) = fs::read_to_string(&prefs) {
                for line in content.lines() {
                    if let Some(rest) = line.strip_prefix("user_pref(\"extensions.zotero.dataDir\", \"") {
                        if let Some(raw) = rest.strip_suffix("\");") {
                            let path = PathBuf::from(raw.replace("\\\\", "\\").replace("\\\"", "\""));
                            if path.join("zotero.sqlite").is_file() {
                                return Some(path);
                            }
                        }
                    }
                }
            }
        }
    }
    let default = home.join("Zotero");
    if default.join("zotero.sqlite").is_file() {
        return Some(default);
    }
    None
}

#[derive(Deserialize)]
struct SqliteRow {
    item_key: String,
    parent_key: Option<String>,
    title: Option<String>,
    creators: Option<String>,
    date: Option<String>,
    journal: Option<String>,
    raw_path: Option<String>,
    library_type: Option<String>,
    group_id: Option<i64>,
    collection_ids: Option<String>,
}

#[derive(Deserialize)]
struct SqliteColRow {
    collection_id: i64,
    name: String,
    parent_id: Option<i64>,
}

fn scan_zotero_library() -> Option<(PathBuf, Vec<ZoteroItemInfo>, Vec<ZoteroCollection>)> {
    let data_dir = detect_zotero_data_dir()?;
    let db = data_dir.join("zotero.sqlite");
    if !db.is_file() {
        return None;
    }
    // Copy sqlite + wal/shm to a temporary directory so we never lock Zotero's live DB.
    let tmp = tempfile::Builder::new().prefix("zotero-ro-").tempdir().ok()?;
    let tmp_db = tmp.path().join("zotero.sqlite");
    fs::copy(&db, &tmp_db).ok()?;
    for suffix in ["-wal", "-shm"] {
        let src = data_dir.join(format!("zotero.sqlite{suffix}"));
        if src.is_file() {
            let _ = fs::copy(&src, tmp.path().join(format!("zotero.sqlite{suffix}")));
        }
    }

    // 1. Read Zotero collections (folders)
    let col_sql = r#"
SELECT c.collectionID AS collection_id, c.collectionName AS name, c.parentCollectionID AS parent_id
FROM collections c
LEFT JOIN deletedCollections dc ON dc.collectionID = c.collectionID
WHERE dc.collectionID IS NULL
ORDER BY c.collectionName COLLATE NOCASE;
"#;
    let col_rows: Vec<SqliteColRow> = Command::new("/usr/bin/sqlite3")
        .args(["-readonly", "-json"])
        .arg(&tmp_db)
        .arg(col_sql)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or_default();

    let col_map: HashMap<i64, (String, Option<i64>)> = col_rows
        .iter()
        .map(|c| (c.collection_id, (c.name.clone(), c.parent_id)))
        .collect();

    let full_path_for = |id: i64| -> String {
        let mut parts = Vec::new();
        let mut cur = Some(id);
        let mut guard = 0;
        while let Some(cid) = cur {
            if guard > 12 {
                break;
            }
            guard += 1;
            if let Some((name, parent)) = col_map.get(&cid) {
                parts.push(name.clone());
                cur = *parent;
            } else {
                break;
            }
        }
        parts.reverse();
        parts.join(" / ")
    };

    // 2. Read PDF attachments along with their collection IDs
    let sql = r#"
SELECT
  att.key AS item_key,
  parent.key AS parent_key,
  COALESCE(
    (SELECT v.value FROM itemData id JOIN fields f ON id.fieldID=f.fieldID JOIN itemDataValues v ON id.valueID=v.valueID WHERE id.itemID=COALESCE(parent.itemID, att.itemID) AND f.fieldName='title' LIMIT 1),
    (SELECT v.value FROM itemData id JOIN fields f ON id.fieldID=f.fieldID JOIN itemDataValues v ON id.valueID=v.valueID WHERE id.itemID=att.itemID AND f.fieldName='title' LIMIT 1),
    ia.path
  ) AS title,
  (SELECT group_concat(COALESCE(NULLIF(c.lastName,''), c.firstName), ', ')
   FROM (SELECT ic.creatorID FROM itemCreators ic WHERE ic.itemID=COALESCE(parent.itemID, att.itemID) ORDER BY ic.orderIndex LIMIT 3) sub
   JOIN creators c ON c.creatorID=sub.creatorID) AS creators,
  (SELECT v.value FROM itemData id JOIN fields f ON id.fieldID=f.fieldID JOIN itemDataValues v ON id.valueID=v.valueID WHERE id.itemID=COALESCE(parent.itemID, att.itemID) AND f.fieldName='date' LIMIT 1) AS date,
  (SELECT v.value FROM itemData id JOIN fields f ON id.fieldID=f.fieldID JOIN itemDataValues v ON id.valueID=v.valueID WHERE id.itemID=COALESCE(parent.itemID, att.itemID) AND f.fieldName='publicationTitle' LIMIT 1) AS journal,
  ia.path AS raw_path,
  lib.type AS library_type,
  grp.groupID AS group_id,
  (SELECT group_concat(ci.collectionID, ',')
   FROM collectionItems ci
   WHERE ci.itemID = COALESCE(parent.itemID, att.itemID) OR ci.itemID = att.itemID) AS collection_ids
FROM itemAttachments ia
JOIN items att ON att.itemID = ia.itemID
JOIN libraries lib ON lib.libraryID = att.libraryID
LEFT JOIN groups grp ON grp.libraryID = att.libraryID
LEFT JOIN items parent ON parent.itemID = ia.parentItemID
LEFT JOIN deletedItems da ON da.itemID = att.itemID
LEFT JOIN deletedItems dp ON dp.itemID = parent.itemID
WHERE ia.contentType = 'application/pdf'
  AND da.itemID IS NULL
  AND dp.itemID IS NULL
ORDER BY att.dateModified DESC
LIMIT 500;
"#;

    let out = Command::new("/usr/bin/sqlite3")
        .arg("-readonly")
        .arg("-json")
        .arg(&tmp_db)
        .arg(sql)
        .output()
        .ok()?;
    if !out.status.success() {
        return Some((data_dir, Vec::new(), Vec::new()));
    }
    let rows: Vec<SqliteRow> = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let mut items = Vec::with_capacity(rows.len());
    let mut col_counts: HashMap<i64, usize> = HashMap::new();

    for row in rows {
        let raw_path = row.raw_path.unwrap_or_default();
        let resolved = if let Some(name) = raw_path.strip_prefix("storage:") {
            data_dir.join("storage").join(&row.item_key).join(name)
        } else if !raw_path.is_empty() && Path::new(&raw_path).is_absolute() {
            PathBuf::from(&raw_path)
        } else {
            continue;
        };
        if !resolved.is_file() {
            continue;
        }
        let kind = match row.library_type.as_deref() {
            Some("group") => format!("g{}", row.group_id.unwrap_or(0)),
            _ => "u".into(),
        };
        let file_name = resolved
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("document.pdf")
            .to_owned();
        let title = row
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.strip_prefix("storage:").unwrap_or(s).to_owned())
            .unwrap_or_else(|| file_name.clone());
        let year = row
            .date
            .as_deref()
            .and_then(|d| {
                d.as_bytes()
                    .windows(4)
                    .find(|w| w.iter().all(|b| b.is_ascii_digit()))
                    .map(|w| String::from_utf8_lossy(w).into_owned())
            })
            .unwrap_or_default();

        let mut item_cols = Vec::new();
        let mut seen_cids = std::collections::HashSet::new();
        if let Some(raw_cids) = row.collection_ids {
            for tok in raw_cids.split(',') {
                if let Ok(cid) = tok.trim().parse::<i64>() {
                    if seen_cids.insert(cid) && col_map.contains_key(&cid) {
                        *col_counts.entry(cid).or_insert(0) += 1;
                        item_cols.push(full_path_for(cid));
                    }
                }
            }
        }

        items.push(ZoteroItemInfo {
            lib_key: format!("{kind}/{}", row.item_key),
            item_key: row.item_key,
            parent_key: row.parent_key,
            title,
            creators: row.creators.unwrap_or_default(),
            year,
            journal: row.journal.unwrap_or_default(),
            file_name,
            path: resolved.to_string_lossy().into_owned(),
            md5: None,
            collections: item_cols,
        });
    }

    let mut collections: Vec<ZoteroCollection> = col_rows
        .into_iter()
        .map(|c| {
            let full_path = full_path_for(c.collection_id);
            let count = col_counts.get(&c.collection_id).copied().unwrap_or(0);
            ZoteroCollection {
                id: c.collection_id,
                name: c.name,
                parent_id: c.parent_id,
                full_path,
                count,
            }
        })
        .collect();
    collections.sort_by(|a, b| a.full_path.to_lowercase().cmp(&b.full_path.to_lowercase()));

    Some((data_dir, items, collections))
}

/* ─────────────────────────── Route Handlers ─────────────────────────── */

pub(crate) async fn library_list(
    State(app): State<Arc<Workbench>>,
) -> Result<Json<Value>, ApiError> {
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());
    let index = app.zotero.load_index(&storage_dir);
    let pending = app.zotero.take_pending();

    let scan = tokio::task::spawn_blocking(scan_zotero_library)
        .await
        .ok()
        .flatten();
    let (zotero_data_dir, zotero_items, zotero_collections) = match scan {
        Some((dir, list, cols)) => (Some(dir.to_string_lossy().into_owned()), list, cols),
        None => (None, Vec::new(), Vec::new()),
    };

    {
        let mut st = app.zotero.inner.lock().unwrap_or_else(|e| e.into_inner());
        for it in &zotero_items {
            st.known_items.insert(it.lib_key.clone(), it.clone());
        }
    }

    let mut merged = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for it in zotero_items {
        seen.insert(it.lib_key.clone());
        let entry = index.entries.get(&it.lib_key);
        let job = app
            .zotero
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .get(&it.lib_key)
            .map(|j| j.state.clone());
        merged.push(json!({
            "lib_key": it.lib_key,
            "item_key": it.item_key,
            "parent_key": it.parent_key,
            "title": it.title,
            "creators": it.creators,
            "year": it.year,
            "journal": it.journal,
            "file_name": it.file_name,
            "path": it.path,
            "collections": it.collections,
            "in_zotero": true,
            "status": entry.map(|e| e.status.as_str()).unwrap_or("unparsed"),
            "done": entry.map(|e| e.done).unwrap_or(0),
            "total": entry.map(|e| e.total).unwrap_or(0),
            "pages": entry.map(|e| e.pages).unwrap_or(0),
            "updated_at": entry.map(|e| e.updated_at.as_str()).unwrap_or(""),
            "folder": entry.map(|e| storage_dir.join("items").join(&e.folder).to_string_lossy().into_owned()),
            "job": job,
        }));
    }

    // Also include previously translated items that are no longer in Zotero or from another library
    for entry in index.entries.values() {
        if seen.contains(&entry.lib_key) {
            continue;
        }
        let exists = Path::new(&entry.source_path).is_file();
        merged.push(json!({
            "lib_key": entry.lib_key,
            "item_key": entry.item_key,
            "parent_key": entry.parent_key,
            "title": entry.title,
            "creators": entry.creators,
            "year": entry.year,
            "journal": "",
            "file_name": entry.file_name,
            "path": entry.source_path,
            "in_zotero": exists,
            "status": entry.status,
            "done": entry.done,
            "total": entry.total,
            "pages": entry.pages,
            "updated_at": entry.updated_at,
            "folder": storage_dir.join("items").join(&entry.folder).to_string_lossy().into_owned(),
            "job": Value::Null,
        }));
    }

    Ok(Json(json!({
        "storage_dir": storage_dir.to_string_lossy(),
        "zotero_data_dir": zotero_data_dir,
        "collections": zotero_collections,
        "items": merged,
        "pending": pending,
    })))
}

pub(crate) async fn pending_open(
    State(app): State<Arc<Workbench>>,
) -> Json<Value> {
    Json(json!({ "pending": app.zotero.take_pending() }))
}

#[derive(Deserialize)]
pub(crate) struct OpenRequest {
    #[serde(flatten)]
    item: ZoteroItemInfo,
    #[serde(default)]
    activate: bool,
}

pub(crate) async fn open_from_bridge(
    State(app): State<Arc<Workbench>>,
    Json(req): Json<OpenRequest>,
) -> Result<Json<Value>, ApiError> {
    if !Path::new(&req.item.path).is_file() {
        return Err(ApiError::bad("找不到该 Zotero 条目的本地 PDF 文件。"));
    }
    app.zotero.set_pending(req.item.clone());
    if req.activate {
        let _ = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg("tell application \"PDF Translator\" to activate")
            .spawn();
    }
    Ok(Json(json!({ "ok": true, "lib_key": req.item.lib_key })))
}

pub(crate) async fn get_doc(
    State(app): State<Arc<Workbench>>,
    AxumPath(key): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let lib_key = decode_key(&key);
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());
    let mut info = app
        .zotero
        .resolve_item(&storage_dir, &lib_key)
        .ok_or_else(|| ApiError::bad("在 Zotero 库中找不到该文献。"))?;

    let pdf_path = PathBuf::from(&info.path);
    if !pdf_path.is_file() {
        return Err(ApiError::bad("PDF 原文件不在本地，请先在 Zotero 中下载附件。"));
    }

    let md5 = tokio::task::spawn_blocking(move || file_md5(&pdf_path))
        .await
        .ok()
        .flatten();
    info.md5 = md5.clone();

    let loaded = app.zotero.load_doc(&storage_dir, &lib_key, md5.as_deref());
    let (doc, entry, stale) = match loaded {
        Some((d, e)) => {
            let stale = d.source.md5.is_some() && md5.is_some() && d.source.md5 != md5;
            (Some(d), Some(e), stale)
        }
        None => (None, None, false),
    };
    let job = app
        .zotero
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .jobs
        .get(&lib_key)
        .map(|j| j.state.clone());

    Ok(Json(json!({
        "info": info,
        "doc": doc,
        "entry": entry,
        "stale": stale,
        "job": job,
        "storage_dir": storage_dir.to_string_lossy(),
        "folder": entry.as_ref().map(|e| storage_dir.join("items").join(&e.folder).to_string_lossy().into_owned()),
    })))
}

pub(crate) async fn serve_pdf(
    State(app): State<Arc<Workbench>>,
    AxumPath(key): AxumPath<String>,
    request: Request,
) -> Result<Response, ApiError> {
    let lib_key = decode_key(&key);
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());
    let info = app
        .zotero
        .resolve_item(&storage_dir, &lib_key)
        .ok_or_else(ApiError::missing)?;
    let path = PathBuf::from(&info.path);
    if !path.is_file() {
        return Err(ApiError::missing());
    }
    let mut response = ServeFile::new(&path)
        .oneshot(request)
        .await
        .map_err(|_| ApiError::missing())?
        .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Deserialize)]
pub(crate) struct SaveExtractedRequest {
    pages: u32,
    #[serde(default)]
    page_sizes: Vec<[f64; 2]>,
    paragraphs: Vec<ZoteroParagraph>,
    sentences: Vec<ZoteroSentence>,
    #[serde(default)]
    lang: Option<String>,
}

pub(crate) async fn save_extracted(
    State(app): State<Arc<Workbench>>,
    AxumPath(key): AxumPath<String>,
    Json(req): Json<SaveExtractedRequest>,
) -> Result<Json<Value>, ApiError> {
    let lib_key = decode_key(&key);
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());
    let mut info = app
        .zotero
        .resolve_item(&storage_dir, &lib_key)
        .ok_or_else(|| ApiError::bad("找不到该文献信息。"))?;
    let pdf_path = PathBuf::from(&info.path);
    info.md5 = tokio::task::spawn_blocking(move || file_md5(&pdf_path))
        .await
        .ok()
        .flatten();

    let old = app
        .zotero
        .load_doc(&storage_dir, &lib_key, info.md5.as_deref())
        .map(|(d, _)| d);
    let opts = app.current_options();
    let now = now_iso();

    let mut sentences = req.sentences;
    if let Some(prev) = &old {
        let mut memo = HashMap::new();
        for s in &prev.sentences {
            if let Some(z) = &s.z {
                memo.insert(s.t.as_str(), z.clone());
            }
        }
        for s in &mut sentences {
            if s.z.is_none() {
                if let Some(z) = memo.get(s.t.as_str()) {
                    s.z = Some(z.clone());
                }
            }
        }
    }

    let mut doc = ZoteroDoc {
        schema: SCHEMA,
        app: "PDF Translator".into(),
        source: info,
        lang: DocLang {
            from: req.lang.unwrap_or_else(|| opts.from.clone()),
            to: opts.to.clone(),
        },
        options: DocOptions {
            skip_references: true,
        },
        service: old.as_ref().and_then(|d| d.service.clone()),
        created_at: old.as_ref().map(|d| d.created_at.clone()).unwrap_or_else(|| now.clone()),
        updated_at: now,
        pages: req.pages,
        page_sizes: req.page_sizes,
        paragraphs: req.paragraphs,
        sentences,
        annotations: old.map(|d| d.annotations).unwrap_or_default(),
    };

    let entry = app
        .zotero
        .save_doc(&storage_dir, &mut doc)
        .map_err(ApiError::bad)?;
    Ok(Json(json!({ "doc": doc, "entry": entry })))
}

#[derive(Deserialize, Default)]
pub(crate) struct TranslateRequest {
    #[serde(default)]
    only_indices: Option<Vec<usize>>,
    #[serde(default)]
    priority_page: Option<u32>,
}

pub(crate) async fn start_translate(
    State(app): State<Arc<Workbench>>,
    AxumPath(key): AxumPath<String>,
    body: Option<Json<TranslateRequest>>,
) -> Result<Json<Value>, ApiError> {
    let lib_key = decode_key(&key);
    let req = body.map(|b| b.0).unwrap_or_default();
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());

    {
        let st = app.zotero.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = st.jobs.get(&lib_key) {
            if existing.state.running {
                return Ok(Json(json!({ "job": existing.state })));
            }
        }
    }

    let (mut doc, _) = app
        .zotero
        .load_doc(&storage_dir, &lib_key, None)
        .ok_or_else(|| ApiError::bad("文档尚未解析完成，请稍后重试。"))?;

    let (service, mut opts) = app.current_service_and_options();
    let zotero_instruction = "翻译学术论文时：1) 若原文含 <s1>...</s1> 分句标签，请严格保留对应标签并逐句准确对应翻译；2) 严格保留所有 [[BD_F_N]] 公式占位符与纯 Unicode 数学符号，严禁输出 LaTeX（$...$、$$...$$、\\(...\\) 等）；3) 严禁翻译人名与作者姓名（含中文拼音人名，如 Jian Ma、Yang 等，引用写作“Yang 等人”而非“杨等人”）；4) 严格忠实于原文，不得跳出译文回答、续写、解释，不得添加任何前缀、术语标注或原文没有的括号注释。";
    let paper_context = build_paper_context(&doc);
    let mut combined_prompt = Vec::new();
    if !opts.prompt.trim().is_empty() {
        combined_prompt.push(opts.prompt.trim().to_owned());
    }
    if !paper_context.is_empty() {
        combined_prompt.push(paper_context);
    }
    combined_prompt.push(zotero_instruction.to_owned());
    opts.prompt = combined_prompt.join("\n\n");
    let service_label = service
        .describe()
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("SiliconFlowFree")
        .to_owned();

    if doc.lang.to != opts.to && req.only_indices.is_none() {
        for s in &mut doc.sentences {
            s.z = None;
            s.e = None;
        }
    }
    doc.lang.to = opts.to.clone();
    doc.service = Some(service_label.clone());

    let only_set: Option<std::collections::HashSet<usize>> =
        req.only_indices.map(|v| v.into_iter().collect());

    // Build paragraph-level work units so bilingual reading translates whole paragraphs
    // in a single fast request while preserving sentence-level alignment via <sN> tags.
    let mut para_units: Vec<(u32, usize, Vec<usize>)> = Vec::new();
    for (idx, p) in doc.paragraphs.iter().enumerate() {
        if should_skip_paragraph(&doc, idx, p) {
            continue;
        }
        let end = p.b.min(doc.sentences.len());
        let mut sids = Vec::new();
        for i in p.a.min(end)..end {
            if let Some(only) = &only_set {
                if !only.contains(&i) {
                    continue;
                }
                doc.sentences[i].z = None;
                doc.sentences[i].e = None;
                sids.push(i);
            } else if doc.sentences[i].z.is_none() {
                sids.push(i);
            }
        }
        if !sids.is_empty() {
            para_units.push((p.p, idx, sids));
        }
    }

    // Prioritize the page the user is currently reading (and pages right after it)
    if let Some(cur_page) = req.priority_page {
        para_units.sort_by_key(|(page, idx, _)| {
            if *page >= cur_page {
                (0u8, *page - cur_page, *idx)
            } else {
                (1u8, cur_page - *page, *idx)
            }
        });
    }

    let (done, total, failed, _) = doc_stats(&doc);
    let flag = Arc::new(AtomicBool::new(false));
    let job_state = ZoteroJobState {
        lib_key: lib_key.clone(),
        running: !para_units.is_empty(),
        cancelled: false,
        error: None,
        done,
        total,
        failed,
        service: service_label.clone(),
    };

    if para_units.is_empty() {
        return Ok(Json(json!({ "job": job_state })));
    }

    {
        let mut st = app.zotero.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.jobs.insert(
            lib_key.clone(),
            ActiveJob {
                state: job_state.clone(),
                flag: flag.clone(),
            },
        );
    }

    let app_bg = app.clone();
    let lib_key_bg = lib_key.clone();
    let storage_bg = storage_dir.clone();
    let handle = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        handle.block_on(run_zotero_translation(
            app_bg,
            lib_key_bg,
            storage_bg,
            doc,
            service,
            opts,
            para_units,
            flag,
        ));
    });

    Ok(Json(json!({ "job": job_state })))
}

fn format_paragraph_prompt(sentences: &[ZoteroSentence], sids: &[usize]) -> String {
    if sids.len() == 1 {
        return sentences[sids[0]].t.clone();
    }
    sids.iter()
        .enumerate()
        .map(|(k, &sid)| format!("<s{}>{}</s{}>", k + 1, sentences[sid].t, k + 1))
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_paragraph_reply(reply: &str, count: usize) -> Vec<Option<String>> {
    if count == 1 {
        let cleaned = reply
            .trim()
            .trim_start_matches("<s1>")
            .trim_end_matches("</s1>")
            .trim()
            .to_owned();
        return vec![(!cleaned.is_empty()).then_some(cleaned)];
    }
    let mut out = vec![None; count];
    for k in 0..count {
        let open = format!("<s{}>", k + 1);
        let close = format!("</s{}>", k + 1);
        if let Some(start) = reply.find(&open) {
            let rest = &reply[start + open.len()..];
            let end = rest
                .find(&close)
                .or_else(|| rest.find(&format!("<s{}>", k + 2)))
                .unwrap_or(rest.len());
            let text = rest[..end].trim();
            if !text.is_empty() {
                out[k] = Some(text.to_owned());
            }
        }
    }
    // If the model ignored <sN> tags and returned a clean single paragraph with matching sentence count,
    // split by sentence punctuation; otherwise leave missing slots as None so single-sentence recovery fills them accurately.
    if out.iter().all(Option::is_none) {
        let plain = reply.trim();
        if !plain.is_empty() {
            let parts: Vec<&str> = plain
                .split_inclusive(['。', '！', '？', '.', '!', '?'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if parts.len() == count {
                for (k, p) in parts.into_iter().enumerate() {
                    out[k] = Some(p.to_owned());
                }
            }
        }
    }
    out
}

async fn run_zotero_translation(
    app: Arc<Workbench>,
    lib_key: String,
    storage_dir: PathBuf,
    mut doc: ZoteroDoc,
    service: Service,
    opts: Options,
    para_units: Vec<(u32, usize, Vec<usize>)>,
    flag: Arc<AtomicBool>,
) {
    let translator = match Translator::new(service) {
        Ok(t) => t,
        Err(err) => {
            finish_zotero_job(&app, &lib_key, &doc, Some(err), false);
            return;
        }
    };

    // Translate 3 paragraphs per batch in parallel for real-time speed while saving after each batch.
    let batch_size = 3;
    let mut last_error: Option<String> = None;

    for chunk in para_units.chunks(batch_size) {
        if flag.load(Ordering::Relaxed) {
            break;
        }
        let mut protected_items: Vec<(String, Option<String>)> = Vec::with_capacity(chunk.len());
        let mut math_maps: Vec<Vec<(String, String)>> = Vec::with_capacity(chunk.len());
        for (_, para_idx, sids) in chunk {
            let raw = format_paragraph_prompt(&doc.sentences, sids);
            let (protected, spans) = crate::math_unicode::protect_math_spans(&raw);
            let ctx = build_preceding_context(&doc, *para_idx);
            protected_items.push((protected, ctx));
            math_maps.push(spans);
        }
        match translator
            .batch_with_context(&protected_items, &[], &opts, &flag)
            .await
        {
            Ok(results) => {
                let mut retry_sids: Vec<(usize, Option<String>)> = Vec::new();
                for (((_, para_idx, sids), spans), res) in chunk
                    .iter()
                    .zip(math_maps.iter())
                    .zip(results.into_iter())
                {
                    let ctx = build_preceding_context(&doc, *para_idx);
                    if res.kept_source {
                        if sids.len() > 1 {
                            for &sid in sids {
                                retry_sids.push((sid, ctx.clone()));
                            }
                        } else {
                            for &sid in sids {
                                doc.sentences[sid].e = Some("保留原文".into());
                            }
                        }
                        continue;
                    }
                    let Some(restored) =
                        crate::math_unicode::restore_math_spans(&res.text, spans)
                    else {
                        for &sid in sids {
                            retry_sids.push((sid, ctx.clone()));
                        }
                        continue;
                    };
                    let parsed = parse_paragraph_reply(&restored, sids.len());
                    for (&sid, slot) in sids.iter().zip(parsed.into_iter()) {
                        match slot {
                            Some(text) => {
                                doc.sentences[sid].z = Some(text);
                                doc.sentences[sid].e = None;
                            }
                            None => {
                                retry_sids.push((sid, ctx.clone()));
                            }
                        }
                    }
                }

                // Single-model sentence-level fallback for any missing <sN> tag or dropped formula placeholder.
                if !retry_sids.is_empty() && !flag.load(Ordering::Relaxed) {
                    let mut single_items = Vec::with_capacity(retry_sids.len());
                    let mut single_maps = Vec::with_capacity(retry_sids.len());
                    for (sid, ctx) in &retry_sids {
                        let (protected, spans) =
                            crate::math_unicode::protect_math_spans(&doc.sentences[*sid].t);
                        single_items.push((protected, ctx.clone()));
                        single_maps.push(spans);
                    }
                    if let Ok(single_results) = translator
                        .batch_with_context(&single_items, &[], &opts, &flag)
                        .await
                    {
                        for (((sid, _), spans), res) in retry_sids
                            .iter()
                            .zip(single_maps.iter())
                            .zip(single_results.into_iter())
                        {
                            if res.kept_source {
                                doc.sentences[*sid].e = Some("保留原文".into());
                            } else if let Some(restored) =
                                crate::math_unicode::restore_math_spans(&res.text, spans)
                            {
                                let cleaned = restored
                                    .trim()
                                    .trim_start_matches("<s1>")
                                    .trim_end_matches("</s1>")
                                    .trim()
                                    .to_owned();
                                if !cleaned.is_empty() {
                                    doc.sentences[*sid].z = Some(cleaned);
                                    doc.sentences[*sid].e = None;
                                } else {
                                    doc.sentences[*sid].e = Some("未返回该句".into());
                                }
                            } else {
                                doc.sentences[*sid].e = Some("公式占位未保留".into());
                            }
                        }
                    }
                }

                let _ = app.zotero.save_doc(&storage_dir, &mut doc);
                let (done, total, failed, _) = doc_stats(&doc);
                let mut st = app.zotero.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(job) = st.jobs.get_mut(&lib_key) {
                    job.state.done = done;
                    job.state.total = total;
                    job.state.failed = failed;
                }
            }
            Err(err) => {
                if flag.load(Ordering::Relaxed) || err == "Canceled" {
                    break;
                }
                last_error = Some(err);
                break;
            }
        }
    }

    let _ = app.zotero.save_doc(&storage_dir, &mut doc);
    let cancelled = flag.load(Ordering::Relaxed);
    finish_zotero_job(&app, &lib_key, &doc, last_error, cancelled);
}

fn finish_zotero_job(
    app: &Workbench,
    lib_key: &str,
    doc: &ZoteroDoc,
    error: Option<String>,
    cancelled: bool,
) {
    let (done, total, failed, _) = doc_stats(doc);
    let mut st = app.zotero.inner.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(job) = st.jobs.get_mut(lib_key) {
        job.state.running = false;
        job.state.cancelled = cancelled;
        job.state.error = error;
        job.state.done = done;
        job.state.total = total;
        job.state.failed = failed;
    }
}

pub(crate) async fn cancel_translate(
    State(app): State<Arc<Workbench>>,
    AxumPath(key): AxumPath<String>,
) -> StatusCode {
    let lib_key = decode_key(&key);
    let st = app.zotero.inner.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(job) = st.jobs.get(&lib_key) {
        job.flag.store(true, Ordering::Relaxed);
    }
    StatusCode::NO_CONTENT
}

pub(crate) async fn delete_doc(
    State(app): State<Arc<Workbench>>,
    AxumPath(key): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let lib_key = decode_key(&key);
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());
    {
        let mut st = app.zotero.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = st.jobs.remove(&lib_key) {
            job.flag.store(true, Ordering::Relaxed);
        }
    }
    let mut index = app.zotero.load_index(&storage_dir);
    if let Some(entry) = index.entries.remove(&lib_key) {
        let _ = fs::remove_dir_all(app.zotero.cache_dir(&storage_dir).join("items").join(&entry.folder));
        app.zotero
            .write_index(&storage_dir, &mut index)
            .map_err(ApiError::bad)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
pub(crate) struct RevealRequest {
    #[serde(default)]
    kind: Option<String>,
}

pub(crate) async fn reveal_folder(
    State(app): State<Arc<Workbench>>,
    body: Option<Json<RevealRequest>>,
) -> Result<StatusCode, ApiError> {
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());
    let _ = app.zotero.ensure_storage(&storage_dir);
    let target = match body.and_then(|b| b.0.kind).as_deref() {
        Some("md") => app.zotero.export_md_dir(&storage_dir),
        Some("pdf") => app.zotero.export_pdf_dir(&storage_dir),
        _ => storage_dir,
    };
    let _ = Command::new("/usr/bin/open").arg(&target).spawn();
    Ok(StatusCode::NO_CONTENT)
}

fn strip_term_markup(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("[[") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("]]") {
            let inner = &after[..end];
            if let Some(sep) = inner.find('|').or_else(|| inner.find('｜')) {
                out.push_str(inner[..sep].trim());
            } else {
                out.push_str(inner);
            }
            rest = &after[end + 2..];
        } else {
            out.push_str("[[");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

pub(crate) async fn export_markdown(
    State(app): State<Arc<Workbench>>,
    AxumPath(key): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let lib_key = decode_key(&key);
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());
    let _ = app.zotero.ensure_storage(&storage_dir);
    let (doc, _) = app
        .zotero
        .load_doc(&storage_dir, &lib_key, None)
        .ok_or_else(|| ApiError::bad("暂无可导出的译文。"))?;
    let mut lines = vec![format!("# {}", doc.source.title), String::new()];
    let by = [doc.source.creators.as_str(), doc.source.year.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    if !by.is_empty() {
        lines.push(format!("*{by}*"));
        lines.push(String::new());
    }
    for (idx, p) in doc.paragraphs.iter().enumerate() {
        if p.k == "other" {
            continue;
        }
        let end = p.b.min(doc.sentences.len());
        let slice = &doc.sentences[p.a.min(end)..end];
        let en = slice
            .iter()
            .map(|s| s.t.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let is_author = is_author_byline_paragraph(&doc, idx, p);
        let zh = if is_author {
            String::new()
        } else {
            crate::math_unicode::normalize_math_to_unicode(&strip_term_markup(
                &slice
                    .iter()
                    .filter_map(|s| s.z.as_deref())
                    .collect::<Vec<_>>()
                    .join(""),
            ))
        };
        if p.k == "heading" && !is_author {
            lines.push(format!("## {en}"));
            if !zh.is_empty() {
                let heading_zh = zh.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
                lines.push(format!("## {heading_zh}"));
            }
            lines.push(String::new());
        } else {
            lines.push(en);
            lines.push(String::new());
            if !zh.is_empty() {
                for line in zh.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        lines.push(">".into());
                    } else {
                        lines.push(format!("> {trimmed}"));
                    }
                }
                lines.push(String::new());
            }
        }
    }
    let prefix = if !doc.source.year.is_empty() {
        format!("{} - ", doc.source.year)
    } else {
        String::new()
    };
    let out_path = app
        .zotero
        .export_md_dir(&storage_dir)
        .join(format!("{prefix}{} · 双语对照.md", slug(&doc.source.title, 72)));
    fs::write(&out_path, lines.join("\n")).map_err(|_| ApiError::disk())?;
    let _ = Command::new("/usr/bin/open").arg("-R").arg(&out_path).spawn();
    Ok(Json(json!({ "path": out_path.to_string_lossy() })))
}

pub(crate) async fn send_to_workspace(
    State(app): State<Arc<Workbench>>,
    AxumPath(key): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let lib_key = decode_key(&key);
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());
    let info = app
        .zotero
        .resolve_item(&storage_dir, &lib_key)
        .ok_or_else(|| ApiError::bad("找不到该 Zotero 文献。"))?;
    let src = PathBuf::from(&info.path);
    if !src.is_file() {
        return Err(ApiError::bad("PDF 原文件不存在。"));
    }
    let doc = app.import_local_file(&src, &info.file_name).await?;
    Ok(Json(doc))
}

#[derive(Deserialize)]
pub(crate) struct AnnotationUpsert {
    #[serde(default)]
    id: Option<String>,
    sid: usize,
    #[serde(default = "default_color")]
    color: String,
    #[serde(default)]
    note: String,
    #[serde(default)]
    starred: bool,
}

fn default_color() -> String {
    "yellow".into()
}

pub(crate) async fn upsert_annotation(
    State(app): State<Arc<Workbench>>,
    AxumPath(key): AxumPath<String>,
    Json(req): Json<AnnotationUpsert>,
) -> Result<Json<Value>, ApiError> {
    let lib_key = decode_key(&key);
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());
    let (mut doc, _) = app
        .zotero
        .load_doc(&storage_dir, &lib_key, None)
        .ok_or_else(|| ApiError::bad("文档尚未加载完成。"))?;
    if req.sid >= doc.sentences.len() {
        return Err(ApiError::bad("标注位置无效。"));
    }
    let color = match req.color.as_str() {
        "yellow" | "red" | "blue" | "green" => req.color,
        _ => "yellow".into(),
    };
    let now = now_iso();
    if let Some(existing) = doc.annotations.iter_mut().find(|a| {
        req.id.as_deref().is_some_and(|id| a.id == id) || a.sid == req.sid
    }) {
        existing.color = color;
        existing.note = req.note.trim().to_owned();
        existing.starred = req.starred;
        existing.updated_at = now;
    } else {
        doc.annotations.push(ZoteroAnnotation {
            id: uuid::Uuid::new_v4().to_string(),
            sid: req.sid,
            color,
            note: req.note.trim().to_owned(),
            starred: req.starred,
            created_at: now.clone(),
            updated_at: now,
        });
    }
    doc.annotations.sort_by_key(|a| a.sid);
    app.zotero
        .save_doc(&storage_dir, &mut doc)
        .map_err(ApiError::bad)?;
    Ok(Json(json!({ "annotations": doc.annotations })))
}

pub(crate) async fn delete_annotation(
    State(app): State<Arc<Workbench>>,
    AxumPath((key, ann_id)): AxumPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let lib_key = decode_key(&key);
    let custom_dir = app.zotero_storage_dir();
    let storage_dir = app.zotero.storage_dir(custom_dir.as_deref());
    let (mut doc, _) = app
        .zotero
        .load_doc(&storage_dir, &lib_key, None)
        .ok_or_else(|| ApiError::bad("文档尚未加载完成。"))?;
    doc.annotations.retain(|a| a.id != ann_id);
    app.zotero
        .save_doc(&storage_dir, &mut doc)
        .map_err(ApiError::bad)?;
    Ok(Json(json!({ "annotations": doc.annotations })))
}

fn decode_key(raw: &str) -> String {
    percent_encoding::percent_decode_str(raw)
        .decode_utf8_lossy()
        .into_owned()
}


/* ─────────────────────────── One-Click Zotero Plugin Installer ─────────────────────────── */

fn find_zotero_app() -> Option<PathBuf> {
    let sys = PathBuf::from("/Applications/Zotero.app");
    if sys.exists() {
        return Some(sys);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let user = home.join("Applications/Zotero.app");
    if user.exists() {
        return Some(user);
    }
    None
}

fn find_zotero_profiles() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let profiles_dir = home.join("Library/Application Support/Zotero/Profiles");
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(&profiles_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && (p.join("prefs.js").is_file() || p.join("extensions").is_dir()) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn is_zotero_running() -> bool {
    Command::new("/usr/bin/pgrep")
        .args(["-x", "zotero"])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn plugin_status_snapshot(data_dir: &Path) -> Value {
    let app = find_zotero_app();
    let profiles = find_zotero_profiles();
    let running = is_zotero_running();
    let mut installed = false;
    let mut up_to_date = false;

    for p in &profiles {
        let xpi = p.join("extensions").join(PLUGIN_XPI_NAME);
        if let Ok(bytes) = fs::read(&xpi) {
            installed = true;
            if bytes == BUNDLED_XPI {
                up_to_date = true;
            }
        }
    }

    let bridge_url = fs::read(data_dir.join("bridge.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("url").and_then(Value::as_str).map(str::to_owned));

    json!({
        "zotero_installed": app.is_some(),
        "zotero_app": app.map(|p| p.to_string_lossy().into_owned()),
        "zotero_running": running,
        "profile_count": profiles.len(),
        "plugin_installed": installed,
        "up_to_date": installed && up_to_date,
        "plugin_id": PLUGIN_ID,
        "bridge_url": bridge_url,
    })
}

pub(crate) async fn plugin_status(State(app): State<Arc<Workbench>>) -> Json<Value> {
    let data_dir = app.zotero.data_dir.clone();
    let status = tokio::task::spawn_blocking(move || plugin_status_snapshot(&data_dir))
        .await
        .unwrap_or_else(|_| json!({ "zotero_installed": false, "plugin_installed": false }));
    Json(status)
}

pub(crate) async fn plugin_install(
    State(app): State<Arc<Workbench>>,
) -> Result<Json<Value>, ApiError> {
    let data_dir = app.zotero.data_dir.clone();
    let result = tokio::task::spawn_blocking(move || install_plugin_blocking(&data_dir))
        .await
        .map_err(|_| ApiError::bad("安装任务意外中断。"))?;
    match result {
        Ok(val) => Ok(Json(val)),
        Err(msg) => Err(ApiError::bad(msg)),
    }
}

fn install_plugin_blocking(data_dir: &Path) -> Result<Value, String> {
    let app_path = find_zotero_app()
        .ok_or_else(|| "未在本机找到 Zotero.app，请先安装 Zotero 后再一键配置。".to_owned())?;

    // If this is a brand-new Mac where Zotero has never been opened, launch it briefly so it creates a profile.
    let mut profiles = find_zotero_profiles();
    if profiles.is_empty() {
        let _ = Command::new("/usr/bin/open").arg(&app_path).spawn();
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            profiles = find_zotero_profiles();
            if !profiles.is_empty() {
                break;
            }
        }
    }
    if profiles.is_empty() {
        return Err("未找到 Zotero 用户配置目录，请先手动打开一次 Zotero 后再重试。".into());
    }

    // Gracefully quit Zotero if running so extension registration and cache refresh are completely safe.
    if is_zotero_running() {
        let _ = Command::new("/usr/bin/osascript")
            .args(["-e", "tell application \"Zotero\" to quit"])
            .output();
        for _ in 0..24 {
            if !is_zotero_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(350));
        }
    }

    for profile in &profiles {
        let ext_dir = profile.join("extensions");
        fs::create_dir_all(&ext_dir)
            .map_err(|e| format!("无法创建 Zotero 扩展目录：{e}"))?;
        let xpi_path = ext_dir.join(PLUGIN_XPI_NAME);
        let tmp_path = ext_dir.join(format!("{PLUGIN_XPI_NAME}.tmp"));
        fs::write(&tmp_path, BUNDLED_XPI)
            .map_err(|e| format!("无法写入插件安装包：{e}"))?;
        fs::rename(&tmp_path, &xpi_path)
            .map_err(|e| format!("无法安装插件文件：{e}"))?;

        // Ensure Zotero auto-enables extensions placed in the profile directory.
        let user_js = profile.join("user.js");
        let existing = fs::read_to_string(&user_js).unwrap_or_default();
        if !existing.contains("extensions.autoDisableScopes") {
            let mut next = existing;
            if !next.is_empty() && !next.ends_with('\n') {
                next.push('\n');
            }
            next.push_str("user_pref(\"extensions.autoDisableScopes\", 0);\n");
            let _ = fs::write(&user_js, next);
        }

        // Clear startup extension cache so Zotero immediately detects and activates the new/updated XPI.
        let _ = fs::remove_file(profile.join("addonStartup.json.lz4"));
    }

    // Automatically launch / wake up Zotero so the bridge connects right away.
    let _ = Command::new("/usr/bin/open").arg(&app_path).spawn();

    Ok(json!({
        "ok": true,
        "installed_profiles": profiles.len(),
        "status": plugin_status_snapshot(data_dir),
    }))
}

pub(crate) async fn plugin_uninstall(
    State(app): State<Arc<Workbench>>,
) -> Result<Json<Value>, ApiError> {
    let data_dir = app.zotero.data_dir.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let profiles = find_zotero_profiles();
        let was_running = is_zotero_running();
        if was_running {
            let _ = Command::new("/usr/bin/osascript")
                .args(["-e", "tell application \"Zotero\" to quit"])
                .output();
            for _ in 0..24 {
                if !is_zotero_running() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(350));
            }
        }
        for profile in &profiles {
            let _ = fs::remove_file(profile.join("extensions").join(PLUGIN_XPI_NAME));
            let _ = fs::remove_file(profile.join("addonStartup.json.lz4"));
        }
        if was_running {
            if let Some(app_path) = find_zotero_app() {
                let _ = Command::new("/usr/bin/open").arg(&app_path).spawn();
            }
        }
        Ok(json!({ "ok": true, "status": plugin_status_snapshot(&data_dir) }))
    })
    .await
    .map_err(|_| ApiError::bad("卸载任务意外中断。"))?;

    match result {
        Ok(v) => Ok(Json(v)),
        Err(e) => Err(ApiError::bad(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DocLang, DocOptions, ZoteroDoc, ZoteroItemInfo, ZoteroParagraph, ZoteroSentence,
        build_paper_context, is_author_byline_paragraph,
    };

    fn sample_doc() -> ZoteroDoc {
        ZoteroDoc {
            schema: 1,
            app: "PDF Translator".into(),
            source: ZoteroItemInfo {
                lib_key: "u/TEST".into(),
                item_key: "TEST".into(),
                parent_key: None,
                title: "A Hierarchical LLM Agent Harness for Simulating Plaza Evacuation and Emergent Behaviors under a Moving Threat".into(),
                creators: "Ma, Tang".into(),
                year: "2026".into(),
                journal: String::new(),
                file_name: "paper.pdf".into(),
                path: "/tmp/paper.pdf".into(),
                md5: None,
                collections: vec![],
            },
            lang: DocLang {
                from: "en".into(),
                to: "zh-CN".into(),
            },
            options: DocOptions {
                skip_references: true,
            },
            service: None,
            created_at: "0".into(),
            updated_at: "0".into(),
            pages: 1,
            page_sizes: vec![],
            paragraphs: vec![
                ZoteroParagraph { p: 1, k: "heading".into(), a: 0, b: 1 },
                ZoteroParagraph { p: 1, k: "heading".into(), a: 1, b: 2 },
                ZoteroParagraph { p: 1, k: "body".into(), a: 2, b: 3 },
                ZoteroParagraph { p: 1, k: "body".into(), a: 3, b: 4 },
            ],
            sentences: vec![
                ZoteroSentence {
                    p: 1,
                    t: "A Hierarchical LLM Agent Harness for Simulating Plaza Evacuation and Emergent Behaviors under a Moving Threat".into(),
                    r: vec![],
                    z: None,
                    e: None,
                },
                ZoteroSentence {
                    p: 1,
                    t: "Jian Maa, Runxin Yua, Tianyu Tanga and Xiaolian Lib".into(),
                    r: vec![],
                    z: None,
                    e: None,
                },
                ZoteroSentence {
                    p: 1,
                    t: "aSchool of Transportation and Logistics, Southwest Jiaotong University, Chengdu, 610031, China".into(),
                    r: vec![],
                    z: None,
                    e: None,
                },
                ZoteroSentence {
                    p: 1,
                    t: "Evacuation simulation under a moving threat requires pedestrians to interpret changing observations and messages alongside personal experience. This study presents Harness, a hierarchical agent architecture driven by large language models.".into(),
                    r: vec![],
                    z: None,
                    e: None,
                },
            ],
            annotations: vec![],
        }
    }

    #[test]
    fn skips_author_byline_but_keeps_title_and_body() {
        let doc = sample_doc();
        assert!(!is_author_byline_paragraph(&doc, 0, &doc.paragraphs[0]));
        assert!(is_author_byline_paragraph(&doc, 1, &doc.paragraphs[1]));
        assert!(!is_author_byline_paragraph(&doc, 2, &doc.paragraphs[2]));
        assert!(!is_author_byline_paragraph(&doc, 3, &doc.paragraphs[3]));
    }

    #[test]
    fn builds_paper_context_with_title_authors_and_abstract() {
        let doc = sample_doc();
        let ctx = build_paper_context(&doc);
        assert!(ctx.contains("A Hierarchical LLM Agent Harness"));
        assert!(ctx.contains("Ma, Tang"));
        assert!(ctx.contains("Evacuation simulation under a moving threat"));
        assert!(ctx.contains("DO NOT translate"));
    }
}
