//! `ToData` 派生展开。

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::{Data, DeriveInput, Fields, FieldsNamed, Ident, Variant};

use crate::attrs::{
    ContainerConfig, FieldConfig, VariantConfig, field_wire_name, variant_field_rule,
    variant_wire_name,
};

/// 为泛型类型参数补上映射约束。
pub fn bounded_generics(mut generics: syn::Generics, trait_name: &str) -> syn::Generics {
    let trait_ident = Ident::new(trait_name, Span::call_site());
    for param in generics.type_params_mut() {
        param.bounds.push(syn::parse_quote!(::data_model::#trait_ident));
    }
    generics
}

/// 展开 `ToData`。
pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let config = ContainerConfig::parse(&input.attrs)?;
    let name = &input.ident;
    let generics = bounded_generics(input.generics.clone(), "ToData");
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let body = match &input.data {
        Data::Struct(data) => struct_body(&data.fields, &config)?,
        Data::Enum(data) => enum_body(&data.variants, &config)?,
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(name, "ToData does not support unions"));
        }
    };
    Ok(quote! {
        impl #impl_generics ::data_model::ToData for #name #ty_generics #where_clause {
            fn to_data(&self) -> ::data_model::DataValue {
                #body
            }
        }
    })
}

fn field_expr(field: &syn::Field, access: &TokenStream2) -> syn::Result<TokenStream2> {
    let config = FieldConfig::parse(&field.attrs)?;
    Ok(if let Some(serialize_with) = &config.serialize_with {
        quote!(#serialize_with(#access))
    } else if let Some(with) = &config.with {
        quote!(#with::to_data(#access))
    } else {
        quote!(::data_model::ToData::to_data(#access))
    })
}

fn named_inserts(
    named: &FieldsNamed,
    container: &ContainerConfig,
    field_rule: Option<crate::rename::RenameRule>,
    access: &dyn Fn(&Ident) -> TokenStream2,
) -> syn::Result<Vec<TokenStream2>> {
    let mut inserts = Vec::new();
    for field in named.named.iter() {
        let config = FieldConfig::parse(&field.attrs)?;
        if config.skip || config.skip_serializing {
            continue;
        }
        let ident = field.ident.as_ref().expect("named field");
        let wire = field_wire_name(ident, &config, field_rule);
        let access_tokens = access(ident);
        let expr = field_expr(field, &access_tokens)?;
        let insert = if config.flatten {
            quote! {
                if let ::data_model::DataValue::Object(__inner) = #expr {
                    for (__k, __v) in __inner.into_fields() {
                        __object.insert(__k, __v);
                    }
                }
            }
        } else {
            quote! {
                {
                    let __value = #expr;
                    __object.insert(#wire, __value);
                }
            }
        };
        let guarded = match &config.skip_serializing_if {
            Some(predicate) => quote! {
                if !(#predicate)(#access_tokens) {
                    #insert
                }
            },
            None => insert,
        };
        inserts.push(guarded);
    }
    Ok(inserts)
}

fn struct_body(fields: &Fields, config: &ContainerConfig) -> syn::Result<TokenStream2> {
    match fields {
        Fields::Unit => Ok(quote!(::data_model::DataValue::Null)),
        Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
            let field = &unnamed.unnamed[0];
            field_expr(field, &quote!(&self.0))
        }
        Fields::Unnamed(unnamed) => {
            let mut items = Vec::with_capacity(unnamed.unnamed.len());
            for (index, field) in unnamed.unnamed.iter().enumerate() {
                let member = syn::Index::from(index);
                items.push(field_expr(field, &quote!(&self.#member))?);
            }
            Ok(quote!(::data_model::DataValue::Array(vec![#(#items),*])))
        }
        Fields::Named(named) => {
            let inserts = named_inserts(named, config, config.rename_all, &|ident| quote!(&self.#ident))?;
            let capacity = named.named.len();
            Ok(quote! {
                {
                    let mut __object = ::data_model::DataObject::with_capacity(#capacity);
                    #(#inserts)*
                    ::data_model::DataValue::Object(__object)
                }
            })
        }
    }
}

fn variant_bindings(variant: &Variant) -> (TokenStream2, Vec<TokenStream2>, Vec<Ident>) {
    let variant_ident = &variant.ident;
    match &variant.fields {
        Fields::Unit => (quote!(Self::#variant_ident), Vec::new(), Vec::new()),
        Fields::Unnamed(unnamed) => {
            let bindings: Vec<Ident> =
                (0..unnamed.unnamed.len()).map(|index| Ident::new(&format!("__f{index}"), Span::call_site())).collect();
            let pattern = quote!(Self::#variant_ident(#(#bindings),*));
            (pattern, bindings.iter().map(|binding| quote!(#binding)).collect(), Vec::new())
        }
        Fields::Named(named) => {
            let names: Vec<Ident> =
                named.named.iter().map(|field| field.ident.clone().expect("named field")).collect();
            let pattern = quote!(Self::#variant_ident { #(#names),* });
            (pattern, names.iter().map(|name| quote!(#name)).collect(), names)
        }
    }
}

fn enum_body(variants: &syn::punctuated::Punctuated<Variant, syn::Token![,]>, config: &ContainerConfig) -> syn::Result<TokenStream2> {
    if variants.is_empty() {
        return Ok(quote!(match *self {}));
    }
    let mut arms = Vec::new();
    for variant in variants.iter() {
        let variant_config = VariantConfig::parse(&variant.attrs)?;
        let label = variant_wire_name(&variant.ident, &variant_config, config);
        let field_rule = variant_field_rule(&variant_config, config);
        let (pattern, _bindings, _names) = variant_bindings(variant);
        let (content, is_unit) = match &variant.fields {
            Fields::Unit => (quote!(::data_model::DataValue::Null), true),
            Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                (field_expr(&unnamed.unnamed[0], &quote!(&__f0))?, false)
            }
            Fields::Unnamed(unnamed) => {
                let mut items = Vec::with_capacity(unnamed.unnamed.len());
                for (index, field) in unnamed.unnamed.iter().enumerate() {
                    let binding = Ident::new(&format!("__f{index}"), Span::call_site());
                    items.push(field_expr(field, &quote!(&#binding))?);
                }
                (quote!(::data_model::DataValue::Array(vec![#(#items),*])), false)
            }
            Fields::Named(named) => {
                let inserts =
                    named_inserts(named, config, field_rule, &|ident| quote!(#ident))?;
                let capacity = named.named.len();
                (
                    quote! {
                        {
                            let mut __object = ::data_model::DataObject::with_capacity(#capacity);
                            #(#inserts)*
                            ::data_model::DataValue::Object(__object)
                        }
                    },
                    false,
                )
            }
        };

        let body = if config.untagged {
            content
        } else if let (Some(tag), Some(content_key)) = (&config.tag, &config.content) {
            if is_unit {
                quote! {
                    {
                        let mut __object = ::data_model::DataObject::with_capacity(1);
                        __object.insert(#tag, ::data_model::DataValue::String(#label.to_owned()));
                        ::data_model::DataValue::Object(__object)
                    }
                }
            } else {
                quote! {
                    {
                        let mut __object = ::data_model::DataObject::with_capacity(2);
                        __object.insert(#tag, ::data_model::DataValue::String(#label.to_owned()));
                        __object.insert(#content_key, #content);
                        ::data_model::DataValue::Object(__object)
                    }
                }
            }
        } else if let Some(tag) = &config.tag {
            match &variant.fields {
                Fields::Unit => quote! {
                    {
                        let mut __object = ::data_model::DataObject::with_capacity(1);
                        __object.insert(#tag, ::data_model::DataValue::String(#label.to_owned()));
                        ::data_model::DataValue::Object(__object)
                    }
                },
                Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                    let inner = field_expr(&unnamed.unnamed[0], &quote!(&__f0))?;
                    quote! {
                        {
                            let mut __object = ::data_model::DataObject::new();
                            __object.insert(#tag, ::data_model::DataValue::String(#label.to_owned()));
                            if let ::data_model::DataValue::Object(__inner) = #inner {
                                for (__k, __v) in __inner.into_fields() {
                                    __object.insert(__k, __v);
                                }
                            }
                            ::data_model::DataValue::Object(__object)
                        }
                    }
                }
                Fields::Named(named) => {
                    let inserts =
                        named_inserts(named, config, field_rule, &|ident| quote!(#ident))?;
                    let capacity = named.named.len() + 1;
                    quote! {
                        {
                            let mut __object = ::data_model::DataObject::with_capacity(#capacity);
                            __object.insert(#tag, ::data_model::DataValue::String(#label.to_owned()));
                            #(#inserts)*
                            ::data_model::DataValue::Object(__object)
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
        } else if is_unit {
            quote!(::data_model::DataValue::String(#label.to_owned()))
        } else {
            quote! {
                {
                    let mut __object = ::data_model::DataObject::with_capacity(1);
                    __object.insert(#label, #content);
                    ::data_model::DataValue::Object(__object)
                }
            }
        };
        arms.push(quote!(#pattern => #body,));
    }
    Ok(quote! {
        match self {
            #(#arms)*
        }
    })
}
