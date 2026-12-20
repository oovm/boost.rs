//! `FromData` 派生展开。

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::{Data, DeriveInput, Fields, FieldsNamed, Ident, Variant};

use crate::attrs::{
    ContainerConfig, DefaultValue, FieldConfig, VariantConfig, field_wire_name, is_option_type,
    variant_field_rule, variant_wire_name,
};
use crate::rename::RenameRule;
use crate::to_data::bounded_generics;

/// 展开 `FromData`。
pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let config = ContainerConfig::parse(&input.attrs)?;
    let name = &input.ident;
    let generics = bounded_generics(input.generics.clone(), "FromData");
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let body = match &input.data {
        Data::Struct(data) => struct_body(name, &data.fields, &config)?,
        Data::Enum(data) => enum_body(name, &data.variants, &config)?,
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(name, "FromData does not support unions"));
        }
    };
    Ok(quote! {
        impl #impl_generics ::data_model::FromData for #name #ty_generics #where_clause {
            fn from_data(value: &::data_model::DataValue) -> ::core::result::Result<Self, ::data_model::DataError> {
                #body
            }
        }
    })
}

fn local_ident(field: &Ident) -> Ident {
    let raw = field.to_string();
    let raw = raw.strip_prefix("r#").unwrap_or(&raw);
    Ident::new(&format!("__field_{raw}"), Span::call_site())
}

fn parse_expr(field: &syn::Field, value_expr: &TokenStream2, wire: &str) -> syn::Result<TokenStream2> {
    let config = FieldConfig::parse(&field.attrs)?;
    let ty = &field.ty;
    Ok(if let Some(deserialize_with) = &config.deserialize_with {
        quote!(#deserialize_with(#value_expr).map_err(|__error| __error.field(#wire))?)
    } else if let Some(with) = &config.with {
        quote!(#with::from_data(#value_expr).map_err(|__error| __error.field(#wire))?)
    } else {
        quote!(<#ty as ::data_model::FromData>::from_data(#value_expr).map_err(|__error| __error.field(#wire))?)
    })
}

fn missing_expr(
    field: &syn::Field,
    config: &FieldConfig,
    container: &ContainerConfig,
    wire: &str,
    default_field: Option<&Ident>,
) -> TokenStream2 {
    let ty = &field.ty;
    match &config.default {
        Some(DefaultValue::Path(path)) => quote!(#path()),
        Some(DefaultValue::Flag) => quote!(<#ty as ::core::default::Default>::default()),
        None if container.default => match default_field {
            Some(ident) => quote!(<Self as ::core::default::Default>::default().#ident),
            None => quote!(<#ty as ::core::default::Default>::default()),
        },
        None if is_option_type(ty) => quote!(::core::option::Option::None),
        None => quote! {
            return ::core::result::Result::Err(
                ::data_model::DataError::new(::std::format!("missing field `{}`", #wire)).field(#wire)
            )
        },
    }
}

struct NamedParse {
    statements: Vec<TokenStream2>,
    bindings: Vec<(Ident, Ident)>,
}

fn named_parse(
    named: &FieldsNamed,
    container: &ContainerConfig,
    field_rule: Option<RenameRule>,
    object_ident: &Ident,
    extra_known: &[String],
    use_self_default: bool,
) -> syn::Result<NamedParse> {
    let mut configs = Vec::new();
    let mut known: Vec<String> = extra_known.to_vec();
    let mut flatten_count = 0usize;
    for field in named.named.iter() {
        let config = FieldConfig::parse(&field.attrs)?;
        let ident = field.ident.clone().expect("named field");
        let wire = field_wire_name(&ident, &config, field_rule);
        if !config.skip && !config.skip_deserializing && !config.flatten {
            known.push(wire.clone());
            known.extend(config.aliases.iter().cloned());
        }
        if config.flatten {
            flatten_count += 1;
        }
        configs.push((field, ident, wire, config));
    }

    let mut statements = Vec::new();
    let mut bindings = Vec::new();
    for (index, (field, ident, wire, config)) in configs.into_iter().enumerate() {
        let binding = local_ident(&ident);
        let ty = &field.ty;
        if config.skip || config.skip_deserializing {
            let init = match &config.default {
                Some(DefaultValue::Path(path)) => quote!(#path()),
                _ => quote!(<#ty as ::core::default::Default>::default()),
            };
            statements.push(quote!(let #binding: #ty = #init;));
        } else if config.flatten {
            let flatten_object = Ident::new(&format!("__flatten_object_{index}"), Span::call_site());
            let flatten_value = Ident::new(&format!("__flatten_value_{index}"), Span::call_site());
            let known_pattern = quote!(#(#known)|*);
            let check = if known.is_empty() {
                quote! {
                    for (__key, __value) in #object_ident.iter() {
                        __rest.push(__key, __value.clone());
                    }
                }
            } else {
                quote! {
                    for (__key, __value) in #object_ident.iter() {
                        if !matches!(__key, #known_pattern) {
                            __rest.push(__key, __value.clone());
                        }
                    }
                }
            };
            statements.push(quote! {
                let #flatten_object = {
                    let mut __rest = ::data_model::DataObject::new();
                    #check
                    __rest
                };
                let #flatten_value = ::data_model::DataValue::Object(#flatten_object);
                let #binding: #ty = <#ty as ::data_model::FromData>::from_data(&#flatten_value)
                    .map_err(|__error| __error.field(#wire))?;
            });
        } else {
            let value_expr = quote!(__value);
            let parse = parse_expr(field, &value_expr, &wire)?;
            let missing = missing_expr(field, &config, container, &wire, use_self_default.then_some(&ident));
            let lookup = config.aliases.iter().fold(quote!(#object_ident.get(#wire)), |current, alias| {
                quote!(#current.or_else(|| #object_ident.get(#alias)))
            });
            statements.push(quote! {
                let #binding: #ty = match #lookup {
                    ::core::option::Option::Some(__value) => #parse,
                    ::core::option::Option::None => #missing,
                };
            });
        }
        bindings.push((ident, binding));
    }

    if container.deny_unknown_fields && flatten_count == 0 {
        if known.is_empty() {
            statements.push(quote! {
                if let ::core::option::Option::Some((__key, _)) = #object_ident.fields().first() {
                    return ::core::result::Result::Err(
                        ::data_model::DataError::new(::std::format!("unknown field `{}`", __key))
                    );
                }
            });
        } else {
            let known_pattern = quote!(#(#known)|*);
            statements.push(quote! {
                for (__key, _) in #object_ident.iter() {
                    match __key {
                        #known_pattern => {}
                        __unknown => {
                            return ::core::result::Result::Err(
                                ::data_model::DataError::new(::std::format!("unknown field `{}`", __unknown))
                            );
                        }
                    }
                }
            });
        }
    }

    Ok(NamedParse { statements, bindings })
}

fn struct_body(name: &Ident, fields: &Fields, config: &ContainerConfig) -> syn::Result<TokenStream2> {
    match fields {
        Fields::Unit => Ok(quote! {
            if !value.is_null() {
                return ::core::result::Result::Err(::data_model::DataError::new(
                    ::std::format!("expected null for {}, found {}", stringify!(#name), value.kind())
                ));
            }
            ::core::result::Result::Ok(Self)
        }),
        Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
            let field = &unnamed.unnamed[0];
            let parse = parse_expr(field, &quote!(value), "")?;
            // 去掉字段前缀（空 wire 不产生路径段）：直接内联解析。
            let config = FieldConfig::parse(&field.attrs)?;
            let ty = &field.ty;
            Ok(if let Some(with) = &config.with {
                quote!(::core::result::Result::Ok(Self(#with::from_data(value)?)))
            } else {
                let _ = parse;
                quote!(::core::result::Result::Ok(Self(<#ty as ::data_model::FromData>::from_data(value)?)))
            })
        }
        Fields::Unnamed(unnamed) => {
            let count = unnamed.unnamed.len();
            let mut items = Vec::with_capacity(count);
            for (index, field) in unnamed.unnamed.iter().enumerate() {
                let ty = &field.ty;
                let config = FieldConfig::parse(&field.attrs)?;
                let parse = if let Some(with) = &config.with {
                    quote!(#with::from_data(&__items[#index]).map_err(|__error| __error.index(#index))?)
                } else {
                    quote!(<#ty as ::data_model::FromData>::from_data(&__items[#index]).map_err(|__error| __error.index(#index))?)
                };
                items.push(parse);
            }
            Ok(quote! {
                let __items = match value {
                    ::data_model::DataValue::Array(__items) => __items,
                    __other => {
                        return ::core::result::Result::Err(::data_model::DataError::new(
                            ::std::format!("expected array for {}, found {}", stringify!(#name), __other.kind())
                        ));
                    }
                };
                if __items.len() != #count {
                    return ::core::result::Result::Err(::data_model::DataError::new(
                        ::std::format!("expected array of length {} for {}, found {}", #count, stringify!(#name), __items.len())
                    ));
                }
                ::core::result::Result::Ok(Self(#(#items),*))
            })
        }
        Fields::Named(named) => {
            let parsed = named_parse(named, config, config.rename_all, &Ident::new("__object", Span::call_site()), &[], true)?;
            let statements = parsed.statements;
            let inits = parsed.bindings.iter().map(|(ident, binding)| quote!(#ident: #binding));
            Ok(quote! {
                let __object = match value {
                    ::data_model::DataValue::Object(__object) => __object,
                    __other => {
                        return ::core::result::Result::Err(::data_model::DataError::new(
                            ::std::format!("expected object for {}, found {}", stringify!(#name), __other.kind())
                        ));
                    }
                };
                #(#statements)*
                ::core::result::Result::Ok(Self { #(#inits),* })
            })
        }
    }
}

fn variant_label_list(variants: &syn::punctuated::Punctuated<Variant, syn::Token![,]>, config: &ContainerConfig) -> syn::Result<String> {
    let mut labels = Vec::with_capacity(variants.len());
    for variant in variants.iter() {
        let variant_config = VariantConfig::parse(&variant.attrs)?;
        labels.push(variant_wire_name(&variant.ident, &variant_config, config));
    }
    Ok(labels.iter().map(|label| format!("`{label}`")).collect::<Vec<_>>().join(", "))
}

fn tuple_payload_construct(
    variant_ident: &Ident,
    unnamed: &syn::FieldsUnnamed,
    payload: &TokenStream2,
) -> syn::Result<TokenStream2> {
    let count = unnamed.unnamed.len();
    let mut items = Vec::with_capacity(count);
    for (index, field) in unnamed.unnamed.iter().enumerate() {
        let ty = &field.ty;
        items.push(quote!(<#ty as ::data_model::FromData>::from_data(&__items[#index]).map_err(|__error| __error.index(#index))?));
    }
    Ok(quote! {
        {
            let __items = match #payload {
                ::data_model::DataValue::Array(__items) => __items,
                __other => {
                    return ::core::result::Result::Err(::data_model::DataError::new(
                        ::std::format!("expected array for variant `{}`, found {}", stringify!(#variant_ident), __other.kind())
                    ));
                }
            };
            if __items.len() != #count {
                return ::core::result::Result::Err(::data_model::DataError::new(
                    ::std::format!("expected array of length {} for variant `{}`, found {}", #count, stringify!(#variant_ident), __items.len())
                ));
            }
            ::core::result::Result::Ok(Self::#variant_ident(#(#items),*))
        }
    })
}

fn variant_payload_construct(
    variant: &Variant,
    container: &ContainerConfig,
    field_rule: Option<RenameRule>,
    payload: &TokenStream2,
) -> syn::Result<TokenStream2> {
    let variant_ident = &variant.ident;
    match &variant.fields {
        Fields::Unit => Ok(quote!(::core::result::Result::Ok(Self::#variant_ident))),
        Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
            let field = &unnamed.unnamed[0];
            let config = FieldConfig::parse(&field.attrs)?;
            let ty = &field.ty;
            Ok(if let Some(with) = &config.with {
                quote!(::core::result::Result::Ok(Self::#variant_ident(#with::from_data(#payload)?)))
            } else {
                quote!(::core::result::Result::Ok(Self::#variant_ident(<#ty as ::data_model::FromData>::from_data(#payload)?)))
            })
        }
        Fields::Unnamed(unnamed) => tuple_payload_construct(variant_ident, unnamed, payload),
        Fields::Named(named) => {
            let object_ident = Ident::new("__object", Span::call_site());
            let parsed = named_parse(named, container, field_rule, &object_ident, &[], false)?;
            let statements = parsed.statements;
            let inits = parsed.bindings.iter().map(|(ident, binding)| quote!(#ident: #binding));
            Ok(quote! {
                {
                    let #object_ident = match #payload {
                        ::data_model::DataValue::Object(__object) => __object,
                        __other => {
                            return ::core::result::Result::Err(::data_model::DataError::new(
                                ::std::format!("expected object for variant `{}`, found {}", stringify!(#variant_ident), __other.kind())
                            ));
                        }
                    };
                    #(#statements)*
                    ::core::result::Result::Ok(Self::#variant_ident { #(#inits),* })
                }
            })
        }
    }
}

fn enum_body(name: &Ident, variants: &syn::punctuated::Punctuated<Variant, syn::Token![,]>, config: &ContainerConfig) -> syn::Result<TokenStream2> {
    if variants.is_empty() {
        return Ok(quote! {
            ::core::result::Result::Err(::data_model::DataError::new(
                ::std::format!("cannot decode uninhabited enum {}", stringify!(#name))
            ))
        });
    }
    let expected = variant_label_list(variants, config)?;

    if config.untagged {
        let mut attempts = Vec::new();
        for variant in variants.iter() {
            let variant_config = VariantConfig::parse(&variant.attrs)?;
            let field_rule = variant_field_rule(&variant_config, config);
            let construct = variant_payload_construct(variant, config, field_rule, &quote!(value))?;
            attempts.push(quote! {
                if let ::core::result::Result::Ok(__variant) = (|| -> ::core::result::Result<Self, ::data_model::DataError> {
                    #construct
                })() {
                    return ::core::result::Result::Ok(__variant);
                }
            });
        }
        return Ok(quote! {
            #(#attempts)*
            ::core::result::Result::Err(::data_model::DataError::new(
                ::std::format!("data did not match any variant of untagged enum {}", stringify!(#name))
            ))
        });
    }

    if let Some(tag) = &config.tag {
        let mut arms = Vec::new();
        for variant in variants.iter() {
            let variant_config = VariantConfig::parse(&variant.attrs)?;
            let label = variant_wire_name(&variant.ident, &variant_config, config);
            let field_rule = variant_field_rule(&variant_config, config);
            let variant_ident = &variant.ident;
            let construct = if let Some(content_key) = &config.content {
                match &variant.fields {
                    Fields::Unit => quote!(::core::result::Result::Ok(Self::#variant_ident)),
                    _ => {
                        let payload = quote! {
                            match __object.get(#content_key) {
                                ::core::option::Option::Some(__payload) => __payload,
                                ::core::option::Option::None => {
                                    return ::core::result::Result::Err(::data_model::DataError::new(
                                        ::std::format!("missing content field `{}`", #content_key)
                                    ));
                                }
                            }
                        };
                        variant_payload_construct(variant, config, field_rule, &payload)?
                    }
                }
            } else {
                match &variant.fields {
                    Fields::Unit => quote!(::core::result::Result::Ok(Self::#variant_ident)),
                    Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                        let field = &unnamed.unnamed[0];
                        let ty = &field.ty;
                        quote! {
                            {
                                let mut __rest = ::data_model::DataObject::new();
                                for (__key, __value) in __object.iter() {
                                    if __key != #tag {
                                        __rest.push(__key, __value.clone());
                                    }
                                }
                                let __inner = ::data_model::DataValue::Object(__rest);
                                ::core::result::Result::Ok(Self::#variant_ident(<#ty as ::data_model::FromData>::from_data(&__inner)?))
                            }
                        }
                    }
                    Fields::Named(named) => {
                        let object_ident = Ident::new("__object", Span::call_site());
                        let parsed = named_parse(named, config, field_rule, &object_ident, &[tag.clone()], false)?;
                        let statements = parsed.statements;
                        let inits = parsed.bindings.iter().map(|(ident, binding)| quote!(#ident: #binding));
                        quote! {
                            {
                                #(#statements)*
                                ::core::result::Result::Ok(Self::#variant_ident { #(#inits),* })
                            }
                        }
                    }
                    Fields::Unnamed(_) => {
                        return Err(syn::Error::new_spanned(
                            variant,
                            "internally tagged enum does not support tuple variants",
                        ));
                    }
                }
            };
            arms.push(quote!(#label => { #construct }));
            for alias in &variant_config.aliases {
                arms.push(quote!(#alias => { #construct }));
            }
        }
        return Ok(quote! {
            let __object = match value {
                ::data_model::DataValue::Object(__object) => __object,
                __other => {
                    return ::core::result::Result::Err(::data_model::DataError::new(
                        ::std::format!("expected object for {}, found {}", stringify!(#name), __other.kind())
                    ));
                }
            };
            let __tag = match __object.get(#tag).and_then(::data_model::DataValue::as_str) {
                ::core::option::Option::Some(__tag) => __tag,
                ::core::option::Option::None => {
                    return ::core::result::Result::Err(::data_model::DataError::new(
                        ::std::format!("missing tag field `{}`", #tag)
                    ));
                }
            };
            match __tag {
                #(#arms,)*
                __other => ::core::result::Result::Err(::data_model::DataError::new(
                    ::std::format!("unknown variant `{}`, expected one of {}", __other, #expected)
                )),
            }
        });
    }

    // 外部标记：字符串形式对应单元变体，单键对象对应带载荷变体。
    let mut unit_arms = Vec::new();
    let mut payload_arms = Vec::new();
    for variant in variants.iter() {
        let variant_config = VariantConfig::parse(&variant.attrs)?;
        let label = variant_wire_name(&variant.ident, &variant_config, config);
        let field_rule = variant_field_rule(&variant_config, config);
        let variant_ident = &variant.ident;
        match &variant.fields {
            Fields::Unit => {
                unit_arms.push(quote!(#label => ::core::result::Result::Ok(Self::#variant_ident),));
                for alias in &variant_config.aliases {
                    unit_arms.push(quote!(#alias => ::core::result::Result::Ok(Self::#variant_ident),));
                }
            }
            _ => {
                let construct = variant_payload_construct(variant, config, field_rule, &quote!(__payload))?;
                payload_arms.push(quote!(#label => { #construct }));
                for alias in &variant_config.aliases {
                    payload_arms.push(quote!(#alias => { #construct }));
                }
            }
        }
    }
    let string_dispatch = if unit_arms.is_empty() {
        quote! {
            __other => ::core::result::Result::Err(::data_model::DataError::new(
                ::std::format!("unknown variant `{}`, expected one of {}", __other, #expected)
            )),
        }
    } else {
        quote! {
            #(#unit_arms)*
            __other => ::core::result::Result::Err(::data_model::DataError::new(
                ::std::format!("unknown variant `{}`, expected one of {}", __other, #expected)
            )),
        }
    };
    let object_dispatch = if payload_arms.is_empty() {
        quote! {
            ::core::result::Result::Err(::data_model::DataError::new(
                ::std::format!("unknown variant `{}`, expected one of {}", __key, #expected)
            ))
        }
    } else {
        quote! {
            match __key.as_str() {
                #(#payload_arms)*
                __other => ::core::result::Result::Err(::data_model::DataError::new(
                    ::std::format!("unknown variant `{}`, expected one of {}", __other, #expected)
                )),
            }
        }
    };
    Ok(quote! {
        match value {
            ::data_model::DataValue::String(__label) => match __label.as_str() {
                #string_dispatch
            },
            ::data_model::DataValue::Object(__object) => {
                let (__key, __payload) = match __object.fields() {
                    [(__key, __payload)] => (__key, __payload),
                    _ => {
                        return ::core::result::Result::Err(::data_model::DataError::new(
                            "expected externally tagged object with exactly one field"
                        ));
                    }
                };
                #object_dispatch
            }
            __other => ::core::result::Result::Err(::data_model::DataError::new(
                ::std::format!("expected string or object for {}, found {}", stringify!(#name), __other.kind())
            )),
        }
    })
}
