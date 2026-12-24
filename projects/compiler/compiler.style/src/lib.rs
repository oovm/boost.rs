//! SCSS 求值与 CSS 发射。
//!
//! 面向产品真实样式输入实现变量、嵌套、mixin、控制流、导入与常用内置函数；
//! 纯标准库实现，文件系统与模块定位由调用方注入 [`Importer`]。

mod css;
mod emit;
mod eval;
pub mod parse;
pub mod tailwind;
mod value;

pub use css::{format_css, minify_css, validate_css};

use std::fmt;
use std::path::Path;

/// 一个可由调用方解析的导入文件。
#[derive(Clone, Debug)]
pub struct ImportedFile {
    /// 规范身份（用于环检测与 `@use` 去重），通常是规范化路径或虚拟模块名。
    pub id: String,
    /// 源文本。
    pub source: String,
}

/// 导入解析回调；Boost 层不绑定具体目录布局。
pub trait Importer {
    /// 从 `from`（规范身份，顶层为 None）解析 `specifier` 对应的样式源。
    fn resolve(&self, specifier: &str, from: Option<&str>) -> Option<ImportedFile>;
}

/// 无导入的解析器，用于只含本地内容或纯文本场景。
pub struct NoImporter;

impl Importer for NoImporter {
    fn resolve(&self, _specifier: &str, _from: Option<&str>) -> Option<ImportedFile> {
        None
    }
}

/// SCSS 编译错误，带源位置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    message: String,
    line: usize,
    column: usize,
}

impl Error {
    /// 构造一条带行列的错误（行列从 1 开始）。
    pub fn new(message: impl Into<String>, line: usize, column: usize) -> Self {
        Self { message: message.into(), line, column }
    }

    /// 错误信息。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 行号（从 1 开始）。
    pub fn line(&self) -> usize {
        self.line
    }

    /// 列号（从 1 开始）。
    pub fn column(&self) -> usize {
        self.column
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "line {} column {}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for Error {}

/// 编译结果别名。
pub type Result<T> = std::result::Result<T, Error>;

/// 将 SCSS 源文本编译为 CSS 文本。
pub fn compile_scss(source: &str, importer: &dyn Importer) -> Result<String> {
    compile_scss_with_id(source, None, importer)
}

/// 将 SCSS 源文本编译为 CSS 文本；`from` 为入口模块的规范身份，用于解析相对导入。
pub fn compile_scss_with_id(source: &str, from: Option<&str>, importer: &dyn Importer) -> Result<String> {
    let items = parse::parse(source)?;
    eval::evaluate(&items, importer, from)
}

/// 编译不含导入的 SCSS 源文本。
pub fn compile_string(source: &str) -> Result<String> {
    compile_scss(source, &NoImporter)
}

/// 基于文件系统的 [`Importer`]：按相对目录与额外搜索路径解析 `.scss` partial。
pub struct FsImporter {
    search_paths: Vec<std::path::PathBuf>,
}

impl FsImporter {
    /// 以给定搜索路径构建导入器。
    pub fn new(search_paths: Vec<std::path::PathBuf>) -> Self {
        Self { search_paths }
    }

    fn candidate_paths(&self, specifier: &str, from: Option<&str>) -> Vec<std::path::PathBuf> {
        let mut bases: Vec<std::path::PathBuf> = Vec::new();
        if let Some(from) = from.filter(|value| !value.starts_with("virtual:")) {
            if let Some(parent) = Path::new(from).parent() {
                bases.push(parent.to_path_buf());
            }
        }
        bases.extend(self.search_paths.iter().cloned());
        let mut candidates = Vec::new();
        for base in bases {
            let direct = base.join(specifier);
            candidates.push(direct.clone());
            if direct.extension().is_none() {
                candidates.push(base.join(format!("{specifier}.scss")));
                candidates.push(base.join(format!("{specifier}.css")));
                if let Some(name) = Path::new(specifier).file_name().and_then(|name| name.to_str()) {
                    if let Some(parent) = Path::new(specifier).parent() {
                        candidates.push(base.join(parent).join(format!("_{name}.scss")));
                    }
                    else {
                        candidates.push(base.join(format!("_{name}.scss")));
                    }
                }
            }
            else if let Some(name) = direct.file_name().and_then(|name| name.to_str()) {
                if !name.starts_with('_') {
                    if let Some(parent) = direct.parent() {
                        candidates.push(parent.join(format!("_{name}")));
                    }
                }
            }
        }
        candidates
    }
}

impl Importer for FsImporter {
    fn resolve(&self, specifier: &str, from: Option<&str>) -> Option<ImportedFile> {
        for candidate in self.candidate_paths(specifier, from) {
            if candidate.is_file() {
                let source = std::fs::read_to_string(&candidate).ok()?;
                let id = candidate.canonicalize().unwrap_or(candidate).to_string_lossy().into_owned();
                return Some(ImportedFile { id, source });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MapImporter(Vec<(&'static str, &'static str)>);

    impl Importer for MapImporter {
        fn resolve(&self, specifier: &str, _from: Option<&str>) -> Option<ImportedFile> {
            self.0.iter().find(|(name, _)| *name == specifier).map(|(name, source)| ImportedFile { id: (*name).to_string(), source: (*source).to_string() })
        }
    }

    #[test]
    fn compiles_variables_nesting_and_mixins() {
        let css = compile_string(
            r#"
            $brand: #336699;
            @mixin button($pad: 4px) {
              padding: $pad;
              border: 1px solid $brand;
            }
            .btn {
              @include button(8px);
              &:hover { color: lighten($brand, 10%); }
            }
            "#,
        )
        .unwrap();
        assert!(css.contains(".btn {"), "{css}");
        assert!(css.contains("padding: 8px;"), "{css}");
        assert!(css.contains("border: 1px solid #336699;"), "{css}");
        assert!(css.contains(".btn:hover {"), "{css}");
    }

    #[test]
    fn compiles_control_flow_and_maps() {
        let css = compile_string(
            r#"
            $colors: (primary: #ff0000, secondary: #00ff00);
            $sizes: 4px 8px;
            @each $name, $value in $colors {
              .text-#{$name} { color: $value; }
            }
            @for $i from 1 through 2 {
              .m-#{$i} { margin: nth($sizes, $i); }
            }
            .flag { @if map-get($colors, primary) == #ff0000 { display: block; } @else { display: none; } }
            "#,
        )
        .unwrap();
        assert!(css.contains(".text-primary {"), "{css}");
        assert!(css.contains("color: #ff0000;"), "{css}");
        assert!(css.contains(".m-2 {"), "{css}");
        assert!(css.contains("margin: 8px;"), "{css}");
        assert!(css.contains("display: block;"), "{css}");
    }

    #[test]
    fn resolves_imports_and_extends_and_content() {
        let importer = MapImporter(vec![("tokens", "$c: #123456;")]);
        let css = compile_scss(
            r#"
            @import "tokens";
            %base { color: $c; }
            .copy { @extend %base; }
            @mixin wrap { .inner { @content; } }
            @include wrap { width: 10px; }
            "#,
            &importer,
        )
        .unwrap();
        assert!(css.contains("color: #123456;"), "{css}");
        assert!(css.contains(".inner {"), "{css}");
        assert!(css.contains("width: 10px;"), "{css}");
        assert!(css.contains(".copy"), "{css}");
    }

    #[test]
    fn reports_errors_instead_of_emitting_partial_css() {
        let missing_var = compile_string(".a { color: $missing; }").unwrap_err();
        assert!(missing_var.to_string().contains("undefined variable"));
        let missing_import = compile_string("@import \"nope\";").unwrap_err();
        assert!(missing_import.to_string().contains("cannot resolve import"));
    }
}
