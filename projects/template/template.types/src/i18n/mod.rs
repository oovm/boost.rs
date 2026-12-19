//! Internationalization support for Dejavu templates

use crate::DejavuResult;
use boost_collection::LruCache;
use std::{collections::HashMap, fmt::Debug, fs, path::Path, time::SystemTime};

/// Translation provider trait for internationalization
pub trait TranslationProvider: AsAny + Debug {
    /// Translate a key with optional arguments
    ///
    /// # Arguments
    /// * `key` - Translation key
    /// * `args` - Optional translation arguments
    /// * `locale` - Locale identifier
    ///
    /// # Returns
    /// Translated string or the key if translation not found
    fn translate(&self, key: &str, args: Option<&HashMap<String, String>>, locale: &str) -> DejavuResult<String>;

    /// Get the current locale
    fn get_locale(&self) -> &str;

    /// Set the current locale
    fn set_locale(&mut self, locale: &str);

    /// Clone the translator
    fn clone_box(&self) -> Box<dyn TranslationProvider>;
}

/// Simple translation data structure
#[derive(Debug, Clone)]
pub struct TranslationData {
    /// Available translations
    pub translations: HashMap<String, HashMap<String, String>>,
    /// Current locale
    pub current_locale: String,
    /// Default locale (fallback)
    pub default_locale: String,
}

impl TranslationData {
    /// Create a new translation data instance
    pub fn new(current_locale: &str, default_locale: &str) -> Self {
        Self { translations: HashMap::new(), current_locale: current_locale.to_string(), default_locale: default_locale.to_string() }
    }

    /// Add translations for a locale
    pub fn add_translations(&mut self, locale: &str, translations: HashMap<String, String>) {
        self.translations.insert(locale.to_string(), translations);
    }

    /// Get translation for a key
    pub fn get_translation(&self, key: &str, locale: &str) -> Option<&String> {
        // Try current locale
        if let Some(lang_translations) = self.translations.get(locale) {
            if let Some(translation) = lang_translations.get(key) {
                return Some(translation);
            }
        }

        // Try default locale as fallback
        if locale != self.default_locale {
            if let Some(lang_translations) = self.translations.get(&self.default_locale) {
                if let Some(translation) = lang_translations.get(key) {
                    return Some(translation);
                }
            }
        }

        None
    }
}

/// Simple implementation of TranslationProvider
#[derive(Debug, Clone)]
pub struct SimpleTranslator {
    /// Translation data
    pub data: TranslationData,
}

impl SimpleTranslator {
    /// Create a new simple translator
    pub fn new(current_locale: &str, default_locale: &str) -> Self {
        Self { data: TranslationData::new(current_locale, default_locale) }
    }

    /// Add translations for a locale
    pub fn add_translations(&mut self, locale: &str, translations: HashMap<String, String>) {
        self.data.add_translations(locale, translations);
    }
}

impl TranslationProvider for SimpleTranslator {
    fn translate(&self, key: &str, args: Option<&HashMap<String, String>>, locale: &str) -> DejavuResult<String> {
        let translation = match self.data.get_translation(key, locale) {
            Some(t) => t.to_string(),
            None => key.to_string(),
        };

        // Handle placeholders if args are provided
        if let Some(args) = args {
            let mut result = translation;
            for (name, value) in args {
                result = result.replace(&format!("{{{}}}", name), value);
            }
            Ok(result)
        }
        else {
            Ok(translation)
        }
    }

    fn get_locale(&self) -> &str {
        &self.data.current_locale
    }

    fn set_locale(&mut self, locale: &str) {
        self.data.current_locale = locale.to_string();
    }

    fn clone_box(&self) -> Box<dyn TranslationProvider> {
        Box::new(self.clone())
    }
}

/// Translation cache key
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TranslationCacheKey {
    /// Translation key
    key: String,
    /// Locale
    locale: String,
    /// Normalized arguments: sorted key/value pairs, so identical argument maps
    /// produce identical keys and different values never collide into one entry.
    args: Option<Vec<(String, String)>>,
}

impl TranslationCacheKey {
    /// Create a new cache key
    pub fn new(key: &str, locale: &str, args: Option<&HashMap<String, String>>) -> Self {
        let args = args.map(|args| {
            let mut pairs: Vec<(String, String)> = args.iter().map(|(name, value)| (name.clone(), value.clone())).collect();
            pairs.sort();
            pairs
        });
        Self { key: key.to_string(), locale: locale.to_string(), args }
    }
}

/// I18n context for runtime internationalization
#[derive(Debug)]
pub struct I18nContext {
    /// Translation provider
    translator: Box<dyn TranslationProvider>,
    /// Translation cache
    translation_cache: LruCache<TranslationCacheKey, String>,
    /// Default cache capacity
    cache_capacity: usize,
}

impl Clone for I18nContext {
    fn clone(&self) -> Self {
        Self {
            translator: self.translator.clone_box(),
            translation_cache: LruCache::new(self.cache_capacity),
            cache_capacity: self.cache_capacity,
        }
    }
}

impl I18nContext {
    /// Create a new I18n context
    pub fn new(translator: Box<dyn TranslationProvider>) -> Self {
        Self {
            translator,
            translation_cache: LruCache::new(1000), // Increased default capacity
            cache_capacity: 1000,
        }
    }

    /// Create a new I18n context with custom cache capacity
    pub fn with_cache_capacity(translator: Box<dyn TranslationProvider>, capacity: usize) -> Self {
        Self { translator, translation_cache: LruCache::new(capacity), cache_capacity: capacity }
    }

    /// Translate a key with optional arguments
    pub fn t(&mut self, key: &str, args: Option<&HashMap<String, String>>) -> DejavuResult<String> {
        let locale = self.translator.get_locale();
        let cache_key = TranslationCacheKey::new(key, locale, args);

        // Check cache first (fast path)
        if let Some(cached) = self.translation_cache.get(&cache_key) {
            return Ok(cached.clone());
        }

        // Translate and cache the result
        let result = self.translator.translate(key, args, locale)?;
        let _ = self.translation_cache.put(cache_key, result.clone());
        Ok(result)
    }

    /// Batch translate multiple keys at once
    pub fn t_batch(&mut self, keys: &[(String, Option<HashMap<String, String>>)]) -> DejavuResult<Vec<String>> {
        let locale = self.translator.get_locale();
        // `None` 表示未命中，避免把合法的空翻译当作 miss。
        let mut results: Vec<Option<String>> = Vec::with_capacity(keys.len());

        // First check cache for all keys
        for (key, args) in keys {
            let cache_key = TranslationCacheKey::new(key, locale, args.as_ref());
            results.push(self.translation_cache.get(&cache_key).cloned());
        }

        // Translate missing keys
        for (index, (key, args)) in keys.iter().enumerate() {
            if results[index].is_some() {
                continue;
            }
            let result = self.translator.translate(key, args.as_ref(), locale)?;
            let cache_key = TranslationCacheKey::new(key, locale, args.as_ref());
            let _ = self.translation_cache.put(cache_key, result.clone());
            results[index] = Some(result);
        }

        Ok(results.into_iter().map(|result| result.unwrap_or_default()).collect())
    }

    /// Get the current locale
    pub fn get_locale(&self) -> &str {
        self.translator.get_locale()
    }

    /// Set the current locale
    pub fn set_locale(&mut self, locale: &str) {
        self.translator.set_locale(locale);
        // Clear cache when locale changes
        self.translation_cache.clear();
    }

    /// Format a number according to the current locale
    pub fn format_number(&self, number: f64) -> String {
        // Simple implementation - in a real-world scenario, use a proper number formatting library
        let locale = self.translator.get_locale();
        match locale {
            "zh" | "zh-CN" | "zh-TW" => {
                // Chinese formatting
                format!("{:.2}", number).replace('.', "。")
            }
            _ => {
                // Default formatting
                format!("{:.2}", number)
            }
        }
    }

    /// Format a date according to the current locale
    pub fn format_date(&self, date: SystemTime) -> String {
        // Simple implementation - in a real-world scenario, use a proper date formatting library
        let locale = self.translator.get_locale();
        let now = SystemTime::now();
        let duration = now.duration_since(date).unwrap_or_default();
        let days = duration.as_secs() / (24 * 3600);

        match locale {
            "zh" | "zh-CN" | "zh-TW" => {
                if days == 0 {
                    "今天".to_string()
                }
                else if days == 1 {
                    "昨天".to_string()
                }
                else if days < 7 {
                    format!("{}天前", days)
                }
                else {
                    format!("{:?}", date)
                }
            }
            _ => {
                if days == 0 {
                    "Today".to_string()
                }
                else if days == 1 {
                    "Yesterday".to_string()
                }
                else if days < 7 {
                    format!("{} days ago", days)
                }
                else {
                    format!("{:?}", date)
                }
            }
        }
    }

    /// Add translations for a locale (only supported for SimpleTranslator)
    pub fn add_translations(&mut self, locale: &str, translations: HashMap<String, String>) -> DejavuResult<()> {
        // Clear cache when adding new translations
        self.translation_cache.clear();

        // Try to downcast to SimpleTranslator using AsAny trait
        if let Some(simple_translator) = AsAny::as_any_mut(&mut *self.translator).downcast_mut::<SimpleTranslator>() {
            simple_translator.add_translations(locale, translations);
            Ok(())
        }
        else {
            Err(crate::DejavuError::ParseError("Adding translations is only supported for SimpleTranslator".to_string()))
        }
    }

    /// Clear the translation cache
    pub fn clear_cache(&mut self) {
        self.translation_cache.clear();
    }

    /// Get current cache size
    pub fn cache_size(&self) -> usize {
        self.translation_cache.len()
    }
}

/// Helper trait to enable downcasting
use std::any::Any;

/// 支持任意类型向下转型的辅助 trait
pub trait AsAny {
    /// 获取对 Any 的不可变引用
    fn as_any(&self) -> &dyn Any;
    /// 获取对 Any 的可变引用
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl<T: Any> AsAny for T {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// 解析 Fluent 资源文本为本 crate 内部消息表。
///
/// 支持 `key = pattern` 形式的简单消息与 `{ $name }` 参数占位；空行与 `#` 注释忽略。
fn parse_ftl_messages(ftl_content: &str) -> DejavuResult<HashMap<String, String>> {
    let mut messages = HashMap::new();
    for line in ftl_content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, pattern)) = trimmed.split_once('=') else {
            return Err(crate::DejavuError::ParseError(format!("invalid FTL entry: `{trimmed}`")));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(crate::DejavuError::ParseError(format!("FTL entry is missing a key: `{trimmed}`")));
        }
        messages.insert(key.to_string(), pattern.trim().to_string());
    }
    Ok(messages)
}

/// 展开 Fluent 模式中的 `{ $name }` 参数占位。
fn format_ftl_pattern(pattern: &str, args: Option<&HashMap<String, String>>) -> String {
    let Some(args) = args else {
        return pattern.to_string();
    };
    let mut result = String::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        result.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            result.push_str(&rest[open..]);
            return result;
        };
        let placeholder = after[..close].trim();
        let name = placeholder.strip_prefix('$').map(str::trim).unwrap_or(placeholder);
        match args.get(name) {
            Some(value) => result.push_str(value),
            None => result.push_str(&rest[open..open + 1 + close + 1]),
        }
        rest = &after[close + 1..];
    }
    result.push_str(rest);
    result
}

/// Fluent translation provider implementation
pub struct FluentTranslator {
    /// 各 locale 的消息表
    bundles: HashMap<String, HashMap<String, String>>,
    /// Current locale
    current_locale: String,
    /// Default locale (fallback)
    default_locale: String,
}

impl Debug for FluentTranslator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FluentTranslator")
            .field("current_locale", &self.current_locale)
            .field("default_locale", &self.default_locale)
            .field("bundle_count", &self.bundles.len())
            .finish()
    }
}

impl FluentTranslator {
    /// Create a new Fluent translator
    pub fn new(current_locale: &str, default_locale: &str) -> Self {
        Self { bundles: HashMap::new(), current_locale: current_locale.to_string(), default_locale: default_locale.to_string() }
    }

    /// Add translations from a .ftl file for a locale
    pub fn add_translations_from_file(&mut self, locale: &str, file_path: &Path) -> DejavuResult<()> {
        let ftl_content = fs::read_to_string(file_path)?;
        self.add_translations_from_string(locale, &ftl_content)
    }

    /// Add translations from a string for a locale
    pub fn add_translations_from_string(&mut self, locale: &str, ftl_content: &str) -> DejavuResult<()> {
        if locale.trim().is_empty() {
            return Err(crate::DejavuError::ParseError("locale identifier is empty".to_string()));
        }
        let messages = parse_ftl_messages(ftl_content)?;
        self.bundles.insert(locale.to_string(), messages);
        Ok(())
    }
}

impl TranslationProvider for FluentTranslator {
    fn translate(&self, key: &str, args: Option<&HashMap<String, String>>, locale: &str) -> DejavuResult<String> {
        // Fast path: try current locale first
        if let Some(bundle) = self.bundles.get(locale) {
            if let Some(pattern) = bundle.get(key) {
                return Ok(format_ftl_pattern(pattern, args));
            }
        }

        // Fallback: try default locale
        if locale != self.default_locale {
            if let Some(bundle) = self.bundles.get(&self.default_locale) {
                if let Some(pattern) = bundle.get(key) {
                    return Ok(format_ftl_pattern(pattern, args));
                }
            }
        }

        // Return key if translation not found
        Ok(key.to_string())
    }

    fn get_locale(&self) -> &str {
        &self.current_locale
    }

    fn set_locale(&mut self, locale: &str) {
        self.current_locale = locale.to_string();
    }

    fn clone_box(&self) -> Box<dyn TranslationProvider> {
        Box::new(FluentTranslator {
            bundles: self.bundles.clone(),
            current_locale: self.current_locale.clone(),
            default_locale: self.default_locale.clone(),
        })
    }
}

impl FluentTranslator {
    /// Get a bundle for a locale, with fallback to default
    pub fn get_bundle(&self, locale: &str) -> Option<&HashMap<String, String>> {
        self.bundles.get(locale).or_else(|| if locale != self.default_locale { self.bundles.get(&self.default_locale) } else { None })
    }
}
