# ActionScript Formatter

The `ActionScriptFormatter` is responsible for converting the ActionScript AST or source code into a beautifully formatted string, adhering to standard coding conventions.

## ✨ Features

- **AST-Based Formatting**: Can generate source code directly from a strongly-typed `ActionScriptRoot`.
- **Indentation Management**: Configurable indentation levels and strings (defaults to 4 spaces).
- **Structure Awareness**: Properly handles spacing between top-level items like classes, interfaces, and imports.

## 🚀 Usage

```rust
use data_text_actionscript::ast::{ActionScriptItem, ActionScriptRoot, ImportDeclaration};
use language_actionscript::ActionScriptFormatter;

let ast_root = ActionScriptRoot {
    items: vec![ActionScriptItem::Import(ImportDeclaration {
        path: "flash.display.Sprite".to_string(),
        span: (0..36).into(),
    })],
};
let formatter = ActionScriptFormatter::new();
let formatted_code = formatter.format_ast(&ast_root);
assert!(formatted_code.contains("import"));
```
