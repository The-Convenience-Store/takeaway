//! Runtime i18n catalog lookup, placeholder formatting, rich-text spans, and reactive
//! `LocaleState`.

use std::{
    borrow::Cow,
    io::Read,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use gpui::{
    AnyElement, App, Bounds, Context, Element, ElementId, Entity, Global, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Render, SharedString, Subscription, Window,
    accesskit,
};

pub const SOURCE_LOCALE: &str = "en";

/// Languages with a bundled catalog. A new language is a `locales/<code>/messages.po` file and
/// an entry here, kept sorted.
pub const SUPPORTED_DISPLAY_LOCALES: &[&str] = &["en"];

const fn find_source_locale_index() -> usize {
    let mut index = 0;
    while index < SUPPORTED_DISPLAY_LOCALES.len() {
        let candidate = SUPPORTED_DISPLAY_LOCALES[index].as_bytes();
        let target = SOURCE_LOCALE.as_bytes();
        if candidate.len() == target.len() && candidate[0] == target[0] && candidate[1] == target[1]
        {
            return index;
        }
        index += 1;
    }
    panic!("SOURCE_LOCALE must be in SUPPORTED_DISPLAY_LOCALES")
}

const EN_LOCALE_INDEX: usize = find_source_locale_index();

/// Process-wide mirror of the active locale for native surfaces built without a GPUI `App`
/// handle (such as `TrayModel::new`). UI views always read `LocaleState` from `cx`.
static ACTIVE_LOCALE_INDEX: AtomicUsize = AtomicUsize::new(EN_LOCALE_INDEX);

const COMPRESSED_CATALOGS: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/i18n_catalogs.bin.gz"));

struct LocaleCatalog {
    code: String,
    entries: Vec<(u32, String)>,
}

struct Catalog {
    msgids: Vec<String>,
    locales: Vec<LocaleCatalog>,
    en_index: usize,
}

impl Catalog {
    fn decode(compressed: &[u8]) -> anyhow::Result<Self> {
        let mut decoder = flate2::read::GzDecoder::new(compressed);
        let mut data = Vec::new();
        decoder.read_to_end(&mut data)?;

        let mut cursor = 0usize;
        let read_bytes = |cursor: &mut usize, len: usize| -> anyhow::Result<&[u8]> {
            let end = cursor
                .checked_add(len)
                .ok_or_else(|| anyhow::anyhow!("i18n catalog length overflow"))?;
            let slice = data
                .get(*cursor..end)
                .ok_or_else(|| anyhow::anyhow!("unexpected EOF in i18n catalog"))?;
            *cursor = end;
            Ok(slice)
        };
        let read_u16 = |cursor: &mut usize| -> anyhow::Result<u16> {
            let bytes = read_bytes(cursor, 2)?;
            Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
        };
        let read_u32 = |cursor: &mut usize| -> anyhow::Result<u32> {
            let bytes = read_bytes(cursor, 4)?;
            Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        };
        let read_str = |cursor: &mut usize, len: usize| -> anyhow::Result<String> {
            let bytes = read_bytes(cursor, len)?;
            Ok(std::str::from_utf8(bytes)?.to_owned())
        };

        let magic = read_bytes(&mut cursor, 4)?;
        anyhow::ensure!(magic == b"TKWY", "invalid i18n catalog header");
        let version = read_u32(&mut cursor)?;
        anyhow::ensure!(version == 1, "unsupported i18n catalog version {version}");
        let msgid_count = read_u32(&mut cursor)? as usize;
        let locale_count = read_u32(&mut cursor)? as usize;

        let mut msgids = Vec::with_capacity(msgid_count);
        for _ in 0..msgid_count {
            let len = read_u32(&mut cursor)? as usize;
            msgids.push(read_str(&mut cursor, len)?);
        }

        let mut locales = Vec::with_capacity(locale_count);
        let mut en_index = None;
        for index in 0..locale_count {
            let code_len = read_u16(&mut cursor)? as usize;
            let entry_count = read_u32(&mut cursor)? as usize;
            let code = read_str(&mut cursor, code_len)?;
            if code == SOURCE_LOCALE {
                en_index = Some(index);
            }
            let mut entries = Vec::with_capacity(entry_count);
            for _ in 0..entry_count {
                let msgid_index = read_u32(&mut cursor)?;
                let text_len = read_u32(&mut cursor)? as usize;
                let text = read_str(&mut cursor, text_len)?;
                entries.push((msgid_index, text));
            }
            locales.push(LocaleCatalog { code, entries });
        }

        let en_index = en_index.ok_or_else(|| anyhow::anyhow!("missing en i18n catalog"))?;
        Ok(Self {
            msgids,
            locales,
            en_index,
        })
    }

    fn lookup_resolved(
        &'static self,
        locale: &'static str,
        msgid: &str,
    ) -> Option<(&'static str, &'static str)> {
        let msgid_index = self
            .msgids
            .binary_search_by(|candidate| candidate.as_str().cmp(msgid))
            .ok()? as u32;
        if let Ok(locale_index) = self
            .locales
            .binary_search_by(|candidate| candidate.code.as_str().cmp(locale))
            && let Ok(entry_index) = self.locales[locale_index]
                .entries
                .binary_search_by_key(&msgid_index, |(idx, _)| *idx)
        {
            return Some((
                self.locales[locale_index].entries[entry_index].1.as_str(),
                locale,
            ));
        }
        if locale != SOURCE_LOCALE
            && let Ok(entry_index) = self.locales[self.en_index]
                .entries
                .binary_search_by_key(&msgid_index, |(idx, _)| *idx)
        {
            return Some((
                self.locales[self.en_index].entries[entry_index].1.as_str(),
                SOURCE_LOCALE,
            ));
        }
        None
    }
}

static CATALOG: OnceLock<Catalog> = OnceLock::new();

fn catalog() -> &'static Catalog {
    CATALOG.get_or_init(|| {
        Catalog::decode(COMPRESSED_CATALOGS).expect("compiled i18n catalogs must be valid")
    })
}

pub fn loaded_locale_count() -> usize {
    catalog().locales.len()
}

pub fn catalog_msgid_count() -> usize {
    catalog().msgids.len()
}

/// Resolves a stored or OS locale tag to a supported display catalog.
pub fn resolve_display_locale(raw: &str) -> &'static str {
    if raw.is_empty() {
        return SOURCE_LOCALE;
    }

    let mut subtags = raw.split(['-', '_']);
    let Some(first) = subtags.next() else {
        return SOURCE_LOCALE;
    };
    if !(2..=3).contains(&first.len()) || !first.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return SOURCE_LOCALE;
    }

    let mut canonical = first.to_ascii_lowercase();
    for subtag in subtags {
        if !(1..=8).contains(&subtag.len())
            || !subtag.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            return SOURCE_LOCALE;
        }
        canonical.push('-');
        canonical.push_str(&subtag.to_ascii_lowercase());
    }

    if let Ok(index) = SUPPORTED_DISPLAY_LOCALES.binary_search(&canonical.as_str()) {
        return SUPPORTED_DISPLAY_LOCALES[index];
    }

    SUPPORTED_DISPLAY_LOCALES
        .binary_search(&first.to_ascii_lowercase().as_str())
        .map_or(SOURCE_LOCALE, |index| SUPPORTED_DISPLAY_LOCALES[index])
}

fn locale_index(locale: &'static str) -> usize {
    SUPPORTED_DISPLAY_LOCALES
        .binary_search(&locale)
        .unwrap_or(EN_LOCALE_INDEX)
}

/// Whether `locale` renders right-to-left in the bundled catalogs.
pub fn is_rtl(locale: &str) -> bool {
    matches!(
        resolve_display_locale(locale),
        "ar" | "fa" | "he" | "ps" | "sd" | "ur" | "yi"
    )
}

/// Active display locale stored as a reactive GPUI global, defaulting to `"en"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocaleState {
    locale: &'static str,
}

impl Default for LocaleState {
    fn default() -> Self {
        Self {
            locale: SOURCE_LOCALE,
        }
    }
}

impl LocaleState {
    pub fn new(raw: &str) -> Self {
        Self {
            locale: resolve_display_locale(raw),
        }
    }

    pub fn locale(&self) -> &'static str {
        self.locale
    }

    pub fn is_rtl(&self) -> bool {
        is_rtl(self.locale)
    }
}

impl Global for LocaleState {}

pub fn current_locale(cx: &App) -> &'static str {
    cx.try_global::<LocaleState>()
        .map_or(SOURCE_LOCALE, LocaleState::locale)
}

pub fn active_locale() -> &'static str {
    let index = ACTIVE_LOCALE_INDEX.load(Ordering::Acquire);
    SUPPORTED_DISPLAY_LOCALES
        .get(index)
        .copied()
        .unwrap_or(SOURCE_LOCALE)
}

/// Updates the reactive `LocaleState` global, mirrors the active locale for tray surfaces,
/// and refreshes all windows when the resolved display locale changes.
pub fn set_locale(raw: &str, cx: &mut App) -> &'static str {
    let next = resolve_display_locale(raw);
    let previous = cx.try_global::<LocaleState>().map(LocaleState::locale);
    ACTIVE_LOCALE_INDEX.store(locale_index(next), Ordering::Release);
    if previous == Some(next) {
        return next;
    }
    cx.set_global(LocaleState { locale: next });
    cx.refresh_windows();
    next
}

/// A resolved catalog lookup paired with the actual BCP 47 locale of the returned text
/// (`SOURCE_LOCALE` when the active catalog fell back to English).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalizedText {
    pub text: &'static str,
    pub locale: &'static str,
}

impl LocalizedText {
    pub const fn english(text: &'static str) -> Self {
        Self {
            text,
            locale: SOURCE_LOCALE,
        }
    }
}

/// Translates a static `msgid` for an explicit `locale` and returns both the translated string
/// and the actual resolved locale (`SOURCE_LOCALE` on fallback).
pub fn t_resolved_for(locale: &str, msgid: &'static str) -> LocalizedText {
    let locale = resolve_display_locale(locale);
    match catalog().lookup_resolved(locale, msgid) {
        Some((text, resolved_locale)) => LocalizedText {
            text,
            locale: resolved_locale,
        },
        None => LocalizedText::english(msgid),
    }
}

/// Translates `msgid` using the active `LocaleState` from `cx` and returns its resolved locale.
pub fn t_resolved(msgid: &'static str, cx: &App) -> LocalizedText {
    t_resolved_for(current_locale(cx), msgid)
}

/// Translates a static `msgid` for an explicit `locale`, returning a `'static` string slice
/// directly from the decompressed catalog (or `msgid` on fallback).
pub fn t_static(locale: &str, msgid: &'static str) -> &'static str {
    t_resolved_for(locale, msgid).text
}

/// Translates `msgid` for an explicit `locale`: active locale -> `en` override -> `msgid`.
pub fn t_for(locale: &str, msgid: &str) -> Cow<'static, str> {
    let locale = resolve_display_locale(locale);
    match catalog().lookup_resolved(locale, msgid) {
        Some((translated, _)) => Cow::Borrowed(translated),
        None => Cow::Owned(msgid.to_owned()),
    }
}

pub fn t_for_shared(locale: &str, msgid: &'static str) -> SharedString {
    SharedString::new_static(t_static(locale, msgid))
}

/// Translates `msgid` using the active `LocaleState` from `cx`.
pub fn t(msgid: &'static str, cx: &App) -> &'static str {
    t_static(current_locale(cx), msgid)
}

pub fn t_shared(msgid: &'static str, cx: &App) -> SharedString {
    SharedString::new_static(t(msgid, cx))
}

/// Translates `msgid` for `locale`, substitutes `{key}` placeholders in a single pass, and
/// returns both the formatted text and its actual resolved locale.
pub fn tf_resolved_for(locale: &str, msgid: &str, args: &[(&str, &str)]) -> (String, &'static str) {
    let locale = resolve_display_locale(locale);
    let (template, resolved_locale) = match catalog().lookup_resolved(locale, msgid) {
        Some((translated, resolved_locale)) => (Cow::Borrowed(translated), resolved_locale),
        None => (Cow::Owned(msgid.to_owned()), SOURCE_LOCALE),
    };
    (format_template(&template, args), resolved_locale)
}

pub fn tf_resolved(msgid: &str, args: &[(&str, &str)], cx: &App) -> (String, &'static str) {
    tf_resolved_for(current_locale(cx), msgid, args)
}

/// Translates `msgid` for `locale` and substitutes only passed `{key}` placeholders in a single
/// pass. Literal Jinja2 `{{ variable }}` / `{% if condition %}` and values containing `{other}`
/// pass through untouched.
pub fn tf_for(locale: &str, msgid: &str, args: &[(&str, &str)]) -> String {
    tf_resolved_for(locale, msgid, args).0
}

pub fn tf(msgid: &str, args: &[(&str, &str)], cx: &App) -> String {
    tf_for(current_locale(cx), msgid, args)
}

fn format_template(template: &str, args: &[(&str, &str)]) -> String {
    if args.is_empty() || !template.contains('{') {
        return template.to_owned();
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while !rest.is_empty() {
        if rest.starts_with("{{") {
            out.push_str("{{");
            rest = &rest[2..];
            continue;
        }
        if rest.starts_with("}}") {
            out.push_str("}}");
            rest = &rest[2..];
            continue;
        }
        if let Some(after_open) = rest.strip_prefix('{') {
            let mut end = None;
            for (offset, ch) in after_open.char_indices() {
                if ch == '}' {
                    end = Some(offset);
                    break;
                }
                if ch == '{' {
                    break;
                }
            }
            if let Some(close_offset) = end {
                let key = &after_open[..close_offset];
                if let Some((_, value)) = args.iter().find(|(candidate, _)| *candidate == key) {
                    out.push_str(value);
                    rest = &after_open[close_offset + 1..];
                    continue;
                }
            }
            out.push('{');
            rest = after_open;
            continue;
        }
        let next_brace = rest.find(['{', '}']).unwrap_or(rest.len());
        if next_brace == 0 {
            let mut chars = rest.chars();
            if let Some(ch) = chars.next() {
                out.push(ch);
                rest = chars.as_str();
            }
        } else {
            out.push_str(&rest[..next_brace]);
            rest = &rest[next_brace..];
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RichSegment {
    Text(String),
    Tagged { index: usize, text: String },
}

/// Parses rich-text `<0>...</0>` spans into ordered plain and tagged segments.
/// Unclosed or non-numeric tags are preserved as literal text.
pub fn rich_segments(translated: &str) -> Vec<RichSegment> {
    let mut segments = Vec::new();
    let mut plain = String::new();
    let mut rest = translated;

    let flush_plain = |plain: &mut String, segments: &mut Vec<RichSegment>| {
        if !plain.is_empty() {
            segments.push(RichSegment::Text(std::mem::take(plain)));
        }
    };

    while !rest.is_empty() {
        if let Some(after_lt) = rest.strip_prefix('<')
            && let Some(gt) = after_lt.find('>')
        {
            let tag = &after_lt[..gt];
            if !tag.is_empty()
                && tag.bytes().all(|byte| byte.is_ascii_digit())
                && let Ok(index) = tag.parse::<usize>()
            {
                let close = format!("</{tag}>");
                let inner_start = &after_lt[gt + 1..];
                if let Some(close_offset) = inner_start.find(&close) {
                    flush_plain(&mut plain, &mut segments);
                    segments.push(RichSegment::Tagged {
                        index,
                        text: inner_start[..close_offset].to_owned(),
                    });
                    rest = &inner_start[close_offset + close.len()..];
                    continue;
                }
            }
        }
        let step = rest.chars().next().map_or(0, char::len_utf8);
        let next = rest[step..]
            .find('<')
            .map_or(rest.len(), |offset| step + offset);
        plain.push_str(&rest[..next]);
        rest = &rest[next..];
    }

    flush_plain(&mut plain, &mut segments);
    segments
}

/// Wraps an element in a transparent AccessKit container tagged with `locale` and its text
/// direction without altering visual layout.
pub fn locale_scope(
    id: impl Into<ElementId>,
    locale: &'static str,
    child: impl IntoElement,
) -> impl IntoElement {
    let locale = resolve_display_locale(locale);
    LocaleScopeElement {
        id: id.into(),
        locale,
        rtl: is_rtl(locale),
        child: child.into_any_element(),
    }
}

/// Transparent subtree wrapper that attaches the active BCP 47 language tag and text
/// direction to its AccessKit container so localized subtrees inherit the active locale.
pub struct LocalizedRoot<V: 'static> {
    id: ElementId,
    inner: Entity<V>,
    _locale_subscription: Subscription,
}

impl<V: 'static> LocalizedRoot<V> {
    pub fn new(inner: Entity<V>, cx: &mut Context<Self>) -> Self {
        Self::with_id("window-locale-root", inner, cx)
    }

    pub fn with_id(id: impl Into<ElementId>, inner: Entity<V>, cx: &mut Context<Self>) -> Self {
        let _locale_subscription = cx.observe_global::<LocaleState>(|_, cx| cx.notify());
        Self {
            id: id.into(),
            inner,
            _locale_subscription,
        }
    }

    pub fn inner(&self) -> &Entity<V> {
        &self.inner
    }
}

impl<V: Render + 'static> Render for LocalizedRoot<V> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = current_locale(cx);
        LocaleScopeElement {
            id: self.id.clone(),
            locale,
            rtl: is_rtl(locale),
            child: self.inner.clone().into_any_element(),
        }
    }
}

struct LocaleScopeElement {
    id: ElementId,
    locale: &'static str,
    rtl: bool,
    child: AnyElement,
}

impl Element for LocaleScopeElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn a11y_role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::GenericContainer)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        node.set_language(self.locale);
        node.set_text_direction(if self.rtl {
            accesskit::TextDirection::RightToLeft
        } else {
            accesskit::TextDirection::LeftToRight
        });
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_catalog_is_english_only() {
        assert_eq!(SUPPORTED_DISPLAY_LOCALES, [SOURCE_LOCALE]);
        assert_eq!(loaded_locale_count(), 1);
        assert!(catalog_msgid_count() > 0);
    }

    #[test]
    fn every_locale_tag_resolves_to_english() {
        for tag in [
            "en",
            "EN-us",
            "en_GB",
            "en-",
            "ko-KR",
            "ko_KR",
            "pt-BR",
            "zh-Hans-CN",
            "fil",
            "eo",
            "not a locale",
            "",
        ] {
            assert_eq!(resolve_display_locale(tag), "en", "{tag}");
        }
    }

    #[test]
    fn lookups_fall_back_to_the_msgid() {
        for locale in ["en", "ko", "es-MX", "ja-JP"] {
            assert_eq!(t_for(locale, "Main language"), "Main language");
            assert_eq!(t_for(locale, "Nonexistent key"), "Nonexistent key");
            assert_eq!(
                t_resolved_for(locale, "General"),
                LocalizedText::english("General")
            );
            assert_eq!(
                tf_resolved_for(locale, "Remove {0}", &[("0", "Korean")]),
                ("Remove Korean".into(), "en")
            );
        }
    }

    /// Unescaped string literals of a Rust source file, skipping comments and char literals.
    fn string_literals(source: &str, found: &mut std::collections::HashSet<String>) {
        let bytes = source.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            let rest = &source[at..];
            if rest.starts_with("//") {
                at += rest.find('\n').unwrap_or(rest.len());
            } else if rest.starts_with("'\\") {
                at += 3 + rest[3..].find('\'').map_or(0, |end| end + 1);
            } else if bytes[at] == b'\'' && bytes.get(at + 2) == Some(&b'\'') {
                at += 3;
            } else if let Some(hashes) = raw_string_hashes(source, at) {
                let start = at + hashes + 2;
                let close = format!("\"{}", "#".repeat(hashes));
                let end = source[start..]
                    .find(&close)
                    .map_or(source.len(), |end| start + end);
                found.insert(source[start..end].to_owned());
                at = end + close.len();
            } else if bytes[at] == b'"' {
                let mut literal = String::new();
                let mut chars = source[at + 1..].char_indices();
                let mut end = source.len();
                while let Some((offset, ch)) = chars.next() {
                    match ch {
                        '"' => {
                            end = at + 1 + offset + 1;
                            break;
                        }
                        '\\' => match chars.next().map(|(_, escaped)| escaped) {
                            Some('n') => literal.push('\n'),
                            Some('t') => literal.push('\t'),
                            // A line continuation drops the line break and the indent after it.
                            Some('\n') => {
                                while chars.clone().next().is_some_and(|(_, c)| c.is_whitespace()) {
                                    chars.next();
                                }
                            }
                            Some('u') => {
                                let hex: String = chars
                                    .by_ref()
                                    .map(|(_, c)| c)
                                    .take_while(|c| *c != '}')
                                    .filter(char::is_ascii_hexdigit)
                                    .collect();
                                literal.extend(
                                    u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32),
                                );
                            }
                            Some(other) => literal.push(other),
                            None => {}
                        },
                        other => literal.push(other),
                    }
                }
                found.insert(literal);
                at = end;
            } else {
                at += rest.chars().next().map_or(1, char::len_utf8);
            }
        }
    }

    /// The number of `#` of a raw string starting at `at`, when one starts there.
    fn raw_string_hashes(source: &str, at: usize) -> Option<usize> {
        let bytes = source.as_bytes();
        let ident = |index: usize| bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_';
        // `r"…"`, and `br"…"` for bytes.
        let starts_token =
            at == 0 || !ident(at - 1) || (bytes[at - 1] == b'b' && (at == 1 || !ident(at - 2)));
        if bytes[at] != b'r' || !starts_token {
            return None;
        }
        let hashes = bytes[at + 1..]
            .iter()
            .take_while(|byte| **byte == b'#')
            .count();
        (bytes.get(at + 1 + hashes) == Some(&b'"')).then_some(hashes)
    }

    fn collect_sources(directory: &std::path::Path, found: &mut std::collections::HashSet<String>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect_sources(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                string_literals(&std::fs::read_to_string(&path).unwrap(), found);
            }
        }
    }

    /// The English catalog holds only strings the app's source still uses, each as itself.
    #[test]
    fn the_english_catalog_matches_the_source_strings() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut literals = std::collections::HashSet::new();
        collect_sources(&root.join("src"), &mut literals);

        let unquote = |line: &str, keyword: &str| {
            let quoted = line.strip_prefix(keyword)?.trim();
            let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
            Some(
                inner
                    .replace("\\n", "\n")
                    .replace("\\t", "\t")
                    .replace("\\\"", "\"")
                    .replace("\\\\", "\\"),
            )
        };
        let catalog = std::fs::read_to_string(root.join("locales/en/messages.po")).unwrap();
        let mut msgid = None;
        let mut entries = 0;
        for line in catalog.lines() {
            if let Some(id) = unquote(line, "msgid ") {
                msgid = Some(id);
            } else if let Some(text) = unquote(line, "msgstr ")
                && let Some(id) = msgid.take().filter(|id| !id.is_empty())
            {
                entries += 1;
                assert_eq!(
                    text, id,
                    "the English text of {id:?} differs from its msgid"
                );
                assert!(
                    literals.contains(&id),
                    "no source file uses the catalog entry {id:?}"
                );
            }
        }
        assert!(entries > 0);
    }

    #[test]
    fn tf_substitutes_named_args_in_a_single_pass_preserving_jinja2() {
        let jinja = "Template content with Jinja2, like {{ variable }} or {% if condition %}";
        assert_eq!(tf_for("en", jinja, &[]), jinja);
        assert_eq!(
            tf_for(
                "en",
                jinja,
                &[("variable", "REPLACED"), ("condition", "NO")]
            ),
            jinja
        );

        // Never recursively re-substitutes values containing another placeholder.
        assert_eq!(
            tf_for(
                "en",
                "{count} of {total} collected",
                &[("count", "{total}"), ("total", "10")]
            ),
            "{total} of 10 collected"
        );

        // Unmatched placeholders remain intact.
        assert_eq!(
            tf_for("en", "{count} of {total} collected", &[("count", "3")]),
            "3 of {total} collected"
        );
    }

    #[test]
    fn rich_segments_parses_plan_label_and_edge_cases() {
        let rendered = tf_for(
            "en",
            "You're on the <0>{planLabel}</0> plan",
            &[("planLabel", "Sample")],
        );
        assert_eq!(
            rich_segments(&rendered),
            vec![
                RichSegment::Text("You're on the ".into()),
                RichSegment::Tagged {
                    index: 0,
                    text: "Sample".into(),
                },
                RichSegment::Text(" plan".into()),
            ]
        );
        assert_eq!(
            rich_segments("<0>First</0><1>Second</1>"),
            vec![
                RichSegment::Tagged {
                    index: 0,
                    text: "First".into(),
                },
                RichSegment::Tagged {
                    index: 1,
                    text: "Second".into(),
                },
            ]
        );
        assert_eq!(
            rich_segments("Unclosed <0>tag stays plain"),
            vec![RichSegment::Text("Unclosed <0>tag stays plain".into())]
        );
        assert!(rich_segments("").is_empty());
    }

    #[test]
    fn rich_segments_handles_multibyte_utf8_text_without_panicking() {
        assert_eq!(
            rich_segments("기본 <0>언어</0>"),
            vec![
                RichSegment::Text("기본 ".into()),
                RichSegment::Tagged {
                    index: 0,
                    text: "언어".into(),
                },
            ]
        );
        assert_eq!(
            rich_segments("한글"),
            vec![RichSegment::Text("한글".into())]
        );
        assert_eq!(
            rich_segments("한<0>글"),
            vec![RichSegment::Text("한<0>글".into())]
        );
    }

    #[test]
    fn no_bundled_locale_is_right_to_left() {
        for locale in ["en", "en-US", "ar", "he", "ko", "zh-Hans"] {
            assert!(!is_rtl(locale), "{locale} resolves to English");
        }
    }

    #[gpui::test]
    fn setting_another_locale_keeps_english(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            assert_eq!(current_locale(cx), "en");
            assert_eq!(set_locale("ko-KR", cx), "en");
            assert_eq!(current_locale(cx), "en");
            assert_eq!(active_locale(), "en");
            assert_eq!(t("Main language", cx), "Main language");
        });
    }
}
