//! Boost 自有错误派生宏：等价替代 thiserror 在仓内实际使用的子集。

use proc_macro::TokenStream;
use quote::quote;
use syn::{
    Attribute, Data, DeriveInput, Fields, Ident, LitStr, Variant,
    parse::{Parse, ParseStream},
    parse_macro_input,
};

struct ErrorAttr {
    transparent: bool,
    message: Option<LitStr>,
}

impl Parse for ErrorAttr {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.peek(LitStr) {
            let message: LitStr = input.parse()?;
            return Ok(Self { transparent: false, message: Some(message) });
        }
        let ident: Ident = input.parse()?;
        if ident == "transparent" {
            return Ok(Self { transparent: true, message: None });
        }
        Err(syn::Error::new_spanned(ident, "unsupported #[error(...)] argument"))
    }
}

fn error_attr(variant: &Variant) -> syn::Result<ErrorAttr> {
    for attr in &variant.attrs {
        if !attr.path().is_ident("error") {
            continue;
        }
        return match &attr.meta {
            syn::Meta::List(list) => list.parse_args::<ErrorAttr>(),
            other => Err(syn::Error::new_spanned(other, "expected #[error(\"...\")] or #[error(transparent)]")),
        };
    }
    Err(syn::Error::new_spanned(variant, "every variant needs #[error(...)]"))
}

fn has_field_flag(attrs: &[Attribute], name: &str) -> bool {
    attrs.iter().any(|attr| attr.path().is_ident(name))
}

struct FieldInfo {
    binding: Ident,
    field: Option<Ident>,
    ty: syn::Type,
    source: bool,
    from: bool,
}

fn collect_fields(fields: &Fields) -> Vec<FieldInfo> {
    match fields {
        Fields::Unit => Vec::new(),
        Fields::Named(named) => named
            .named
            .iter()
            .map(|field| {
                let ident = field.ident.clone().expect("named field");
                FieldInfo {
                    binding: ident.clone(),
                    field: Some(ident),
                    ty: field.ty.clone(),
                    source: has_field_flag(&field.attrs, "source") || has_field_flag(&field.attrs, "from"),
                    from: has_field_flag(&field.attrs, "from"),
                }
            })
            .collect(),
        Fields::Unnamed(unnamed) => unnamed
            .unnamed
            .iter()
            .enumerate()
            .map(|(index, field)| FieldInfo {
                binding: Ident::new(&format!("__f{index}"), proc_macro2::Span::call_site()),
                field: None,
                ty: field.ty.clone(),
                source: has_field_flag(&field.attrs, "source") || has_field_flag(&field.attrs, "from"),
                from: has_field_flag(&field.attrs, "from"),
            })
            .collect(),
    }
}

/// 把格式串里的 `{0}` / `{0:?}` 改成绑定名 `{__f0}`，避免把字段名重复写进参数列表。
fn rewrite_tuple_indices(message: &LitStr) -> syn::Result<LitStr> {
    let text = message.value();
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 8);
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '{' {
            if index + 1 < chars.len() && chars[index + 1] == '{' {
                out.push('{');
                out.push('{');
                index += 2;
                continue;
            }
            let mut cursor = index + 1;
            while cursor < chars.len() && chars[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor > index + 1 && (cursor == chars.len() || chars[cursor] == '}' || chars[cursor] == ':') {
                out.push_str("{__f");
                out.extend(chars[index + 1..cursor].iter());
                index = cursor;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    Ok(LitStr::new(&out, message.span()))
}

fn is_path_like(ty: &syn::Type) -> bool {
    let text = quote!(#ty).to_string();
    ["PathBuf", "Path", "OsString", "OsStr"]
        .iter()
        .any(|name| text.split(|ch: char| !ch.is_alphanumeric() && ch != '_').any(|token| token == *name))
}

/// 判断格式串里是否以 Display 形式引用了该字段（thiserror 会把 Path 字段转成 `.display()`）。
fn uses_display_placeholder(message: &str, name: &str) -> bool {
    let bytes = message.as_bytes();
    let needle = format!("{{{name}");
    let mut search_from = 0;
    while let Some(found) = message[search_from..].find(&needle) {
        let start = search_from + found;
        let after = start + needle.len();
        if after < bytes.len() {
            let next = bytes[after] as char;
            if next == '}' {
                return true;
            }
            if next == ':' {
                if let Some(close) = message[after..].find('}') {
                    let spec = &message[after + 1..after + close];
                    if !spec.contains('?') {
                        return true;
                    }
                }
            }
        }
        search_from = start + 1;
    }
    false
}

fn expand(input: DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let name = &input.ident;
    let Data::Enum(data) = &input.data
    else {
        return Err(syn::Error::new_spanned(&input, "boost_error::Error only supports enums"));
    };

    let mut display_arms = Vec::new();
    let mut source_arms = Vec::new();
    let mut from_impls = Vec::new();
    let mut has_source = false;

    for variant in &data.variants {
        let ident = &variant.ident;
        let attr = error_attr(variant)?;
        let fields = collect_fields(&variant.fields);

        let pattern = match &variant.fields {
            Fields::Unit => quote! { Self::#ident },
            Fields::Named(_) => {
                let names: Vec<&Ident> = fields.iter().filter_map(|field| field.field.as_ref()).collect();
                quote! { Self::#ident { #(#names),* } }
            }
            Fields::Unnamed(_) => {
                let bindings: Vec<&Ident> = fields.iter().map(|field| &field.binding).collect();
                quote! { Self::#ident(#(#bindings),*) }
            }
        };

        let display = if attr.transparent {
            if fields.len() != 1 {
                return Err(syn::Error::new_spanned(variant, "#[error(transparent)] needs exactly one field"));
            }
            let binding = &fields[0].binding;
            quote! { ::std::write!(__formatter, "{}", #binding) }
        }
        else {
            let message = attr.message.ok_or_else(|| syn::Error::new_spanned(variant, "#[error(...)] must carry a message literal"))?;
            let message = if matches!(variant.fields, Fields::Unnamed(_)) { rewrite_tuple_indices(&message)? } else { message };
            let text = message.value();
            let path_lets = fields.iter().filter_map(|field| {
                let field_name = field.field.as_ref()?;
                if !is_path_like(&field.ty) || !uses_display_placeholder(&text, &field_name.to_string()) {
                    return None;
                }
                let binding = &field.binding;
                Some(quote! { let #binding = #binding.display(); })
            });
            let path_lets: Vec<_> = path_lets.collect();
            if path_lets.is_empty() {
                quote! { ::std::write!(__formatter, #message) }
            }
            else {
                quote! {{
                    #(#path_lets)*
                    ::std::write!(__formatter, #message)
                }}
            }
        };
        display_arms.push(quote! { #pattern => #display });

        if attr.transparent {
            let binding = &fields[0].binding;
            has_source = true;
            source_arms.push(quote! { #pattern => ::std::error::Error::source(#binding) });
        }
        else if let Some(field) = fields.iter().find(|field| field.source) {
            let binding = &field.binding;
            has_source = true;
            source_arms.push(quote! {
                #pattern => ::std::option::Option::Some(#binding as &(dyn ::std::error::Error + 'static))
            });
        }

        for field in fields.iter().filter(|field| field.from) {
            let ty = &field.ty;
            let body = match &field.field {
                Some(field_name) => quote! { Self::#ident { #field_name: __source } },
                None => {
                    if fields.len() != 1 {
                        return Err(syn::Error::new_spanned(variant, "#[from] is only supported on single-field variants"));
                    }
                    quote! { Self::#ident(__source) }
                }
            };
            from_impls.push(quote! {
                impl ::std::convert::From<#ty> for #name {
                    fn from(__source: #ty) -> Self {
                        #body
                    }
                }
            });
        }
    }

    let source_body = if has_source {
        quote! {
            match self {
                #(#source_arms),*
                , _ => ::std::option::Option::None
            }
        }
    }
    else {
        quote! { ::std::option::Option::None }
    };

    Ok(quote! {
        impl ::std::fmt::Display for #name {
            #[allow(unused_variables)]
            fn fmt(&self, __formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                match self {
                    #(#display_arms),*
                }
            }
        }

        impl ::std::error::Error for #name {
            #[allow(unused_variables)]
            fn source(&self) -> ::std::option::Option<&(dyn ::std::error::Error + 'static)> {
                #source_body
            }
        }

        #(#from_impls)*
    })
}

/// 为错误枚举派生 `Display`、`std::error::Error` 与 `From`。
#[proc_macro_derive(Error, attributes(error, from, source))]
pub fn derive_error(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(input).unwrap_or_else(|error| error.to_compile_error()).into()
}
