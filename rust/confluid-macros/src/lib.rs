//! Procedural macros for `confluid`: `#[configurable]`, `#[derive(Configurable)]`, and `#[output]`.
//!
//! Supports:
//! - `#[configurable(...)]` on structs (auto-registers into the global `confluid` registry via
//!   `inventory`, implements `Configurable`, extracts `///` docstrings, field defaults, constraints,
//!   `partial` / `mandatory` / `no_broadcast` / `skip` / `extra_kwargs` markers, and trait-object
//!   upcasters via `implements(TraitA, TraitB)`).
//! - `#[configurable]` on `impl` blocks containing `#[output]` methods (registers `OutputSpec`
//!   entries without ever invoking getters during `configure()` or `dump()`).
//! - `#[configurable(...)]` on factory `fn` items (registers callable builder functions).

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{
    parenthesized, parse_macro_input, Attribute, Expr, Fields, FnArg, Ident, ImplItem, Item,
    ItemFn, ItemImpl, ItemStruct, Lit, Meta, Pat, ReturnType, Token, Type,
};

#[derive(Default)]
struct StructOpts {
    name: Option<String>,
    category: Option<String>,
    group: Option<String>,
    task: Option<String>,
    role: Option<String>,
    framework: Option<String>,
    broadcast: BroadcastOpt,
    strict_attrs: bool,
    random: bool,
    constant: bool,
    eager: bool,
    validate: Option<bool>,
    solidify: Option<syn::Path>,
    broadcast_attrs: Vec<String>,
    implements: Vec<syn::Path>,
}

#[derive(Default, Clone, Copy)]
enum BroadcastOpt {
    #[default]
    All,
    None,
    Declared,
}

impl Parse for StructOpts {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut opts = StructOpts::default();
        while !input.is_empty() {
            let ident: Ident = input.parse()?;
            let key = ident.to_string();
            match key.as_str() {
                "implements" => {
                    let content;
                    parenthesized!(content in input);
                    let paths: Punctuated<syn::Path, Token![,]> =
                        content.parse_terminated(syn::Path::parse, Token![,])?;
                    opts.implements.extend(paths);
                }
                "broadcast_attrs" => {
                    input.parse::<Token![=]>()?;
                    let expr: Expr = input.parse()?;
                    if let Expr::Array(arr) = expr {
                        for elem in arr.elems {
                            if let Expr::Lit(ref el) = elem {
                                if let Lit::Str(ref s) = el.lit {
                                    opts.broadcast_attrs.push(s.value());
                                    continue;
                                }
                            }
                            return Err(syn::Error::new_spanned(
                                elem,
                                "broadcast_attrs expects string literals",
                            ));
                        }
                    } else {
                        return Err(syn::Error::new_spanned(
                            expr,
                            "broadcast_attrs expects `[...]` array of string literals",
                        ));
                    }
                }
                "name" | "category" | "group" | "task" | "role" | "framework" => {
                    input.parse::<Token![=]>()?;
                    let lit: syn::LitStr = input.parse()?;
                    let val = Some(lit.value());
                    match key.as_str() {
                        "name" => opts.name = val,
                        "category" => opts.category = val,
                        "group" => opts.group = val,
                        "task" => opts.task = val,
                        "role" => opts.role = val,
                        "framework" => opts.framework = val,
                        _ => unreachable!(),
                    }
                }
                "broadcast" => {
                    if input.peek(Token![=]) {
                        input.parse::<Token![=]>()?;
                        let lit: Lit = input.parse()?;
                        match lit {
                            Lit::Bool(b) => {
                                opts.broadcast = if b.value {
                                    BroadcastOpt::All
                                } else {
                                    BroadcastOpt::None
                                };
                            }
                            Lit::Str(s) if s.value() == "declared" => {
                                opts.broadcast = BroadcastOpt::Declared;
                            }
                            other => {
                                return Err(syn::Error::new_spanned(
                                    other,
                                    "broadcast must be `true`, `false`, or `\"declared\"`",
                                ));
                            }
                        }
                    } else {
                        opts.broadcast = BroadcastOpt::All;
                    }
                }
                "strict_attrs" | "random" | "constant" | "eager" | "validate" => {
                    let val = if input.peek(Token![=]) {
                        input.parse::<Token![=]>()?;
                        let b: syn::LitBool = input.parse()?;
                        b.value
                    } else {
                        true
                    };
                    match key.as_str() {
                        "strict_attrs" => opts.strict_attrs = val,
                        "random" => opts.random = val,
                        "constant" => opts.constant = val,
                        "eager" => opts.eager = val,
                        "validate" => opts.validate = Some(val),
                        _ => unreachable!(),
                    }
                }
                "solidify" => {
                    input.parse::<Token![=]>()?;
                    let path: syn::Path = input.parse()?;
                    opts.solidify = Some(path);
                }
                _ => {
                    return Err(syn::Error::new(
                        ident.span(),
                        format!("unknown #[configurable] argument `{key}`"),
                    ));
                }
            }
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }
        if opts.random && opts.constant {
            return Err(syn::Error::new(
                Span::call_site(),
                "`random` and `constant` marks are mutually exclusive",
            ));
        }
        Ok(opts)
    }
}

#[derive(Default)]
struct FieldOpts {
    default_expr: Option<Expr>,
    use_default_trait: bool,
    partial: bool,
    mandatory: bool,
    no_broadcast: bool,
    skip: bool,
    extra_kwargs: bool,
    ge: Option<f64>,
    le: Option<f64>,
    gt: Option<f64>,
    lt: Option<f64>,
    min_len: Option<usize>,
    max_len: Option<usize>,
    pattern: Option<String>,
}

fn expr_to_f64(expr: &Expr) -> syn::Result<f64> {
    match expr {
        Expr::Lit(lit) => match &lit.lit {
            Lit::Float(f) => f.base10_parse::<f64>(),
            Lit::Int(i) => i.base10_parse::<f64>(),
            _ => Err(syn::Error::new_spanned(expr, "expected numeric literal")),
        },
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => Ok(-expr_to_f64(&u.expr)?),
        _ => Err(syn::Error::new_spanned(expr, "expected numeric literal")),
    }
}

fn parse_field_opts(attrs: &[Attribute]) -> syn::Result<(FieldOpts, Vec<Attribute>)> {
    let mut opts = FieldOpts::default();
    let mut kept = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("confluid") {
            kept.push(attr.clone());
            continue;
        }
        attr.parse_nested_meta(|meta| {
            let ident = meta
                .path
                .get_ident()
                .ok_or_else(|| meta.error("expected identifier in #[confluid(...)]"))?
                .to_string();
            match ident.as_str() {
                "default" => {
                    if meta.input.peek(Token![=]) {
                        let expr: Expr = meta.value()?.parse()?;
                        opts.default_expr = Some(expr);
                    } else {
                        opts.use_default_trait = true;
                    }
                }
                "partial" => opts.partial = true,
                "mandatory" => opts.mandatory = true,
                "no_broadcast" => opts.no_broadcast = true,
                "skip" => opts.skip = true,
                "extra_kwargs" => opts.extra_kwargs = true,
                "ge" | "le" | "gt" | "lt" => {
                    let expr: Expr = meta.value()?.parse()?;
                    let val = expr_to_f64(&expr)?;
                    match ident.as_str() {
                        "ge" => opts.ge = Some(val),
                        "le" => opts.le = Some(val),
                        "gt" => opts.gt = Some(val),
                        "lt" => opts.lt = Some(val),
                        _ => unreachable!(),
                    }
                }
                "min_len" | "max_len" => {
                    let lit: syn::LitInt = meta.value()?.parse()?;
                    let val = lit.base10_parse::<usize>()?;
                    if ident == "min_len" {
                        opts.min_len = Some(val);
                    } else {
                        opts.max_len = Some(val);
                    }
                }
                "pattern" => {
                    let lit: syn::LitStr = meta.value()?.parse()?;
                    opts.pattern = Some(lit.value());
                }
                other => {
                    return Err(meta.error(format!("unknown #[confluid(...)] option `{other}`")));
                }
            }
            Ok(())
        })?;
    }
    Ok((opts, kept))
}

fn extract_doc(attrs: &[Attribute]) -> Option<String> {
    let mut lines = Vec::new();
    for attr in attrs {
        if attr.path().is_ident("doc") {
            if let Meta::NameValue(nv) = &attr.meta {
                if let Expr::Lit(el) = &nv.value {
                    if let Lit::Str(s) = &el.lit {
                        lines.push(s.value().trim().to_string());
                    }
                }
            }
        }
    }
    let joined = lines.join(" ").trim().to_string();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

fn is_partial_type(ty: &Type) -> bool {
    if let Type::Path(tp) = ty {
        if let Some(seg) = tp.path.segments.last() {
            return seg.ident == "Partial";
        }
    }
    false
}

fn opt_str_tokens(opt: &Option<String>) -> TokenStream2 {
    match opt {
        Some(s) => quote!(::core::option::Option::Some(#s)),
        None => quote!(::core::option::Option::None),
    }
}

fn opt_f64_tokens(opt: Option<f64>) -> TokenStream2 {
    match opt {
        Some(v) => quote!(::core::option::Option::Some(#v)),
        None => quote!(::core::option::Option::None),
    }
}

fn opt_usize_tokens(opt: Option<usize>) -> TokenStream2 {
    match opt {
        Some(v) => quote!(::core::option::Option::Some(#v)),
        None => quote!(::core::option::Option::None),
    }
}

fn expand_struct(opts: StructOpts, mut item: ItemStruct) -> syn::Result<TokenStream2> {
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[configurable] structs must be concrete (non-generic) so they can be registered in the global registry",
        ));
    }
    let struct_ident = &item.ident;
    let reg_name = opts.name.unwrap_or_else(|| struct_ident.to_string());
    let derived_cat = match (&opts.category, &opts.task, &opts.role) {
        (Some(c), _, _) => Some(c.clone()),
        (None, Some(t), Some(r)) => Some(format!("{t}_{r}")),
        _ => None,
    };
    let cat_tok = opt_str_tokens(&derived_cat);
    let grp_tok = opt_str_tokens(&opts.group);
    let task_tok = opt_str_tokens(&opts.task);
    let role_tok = opt_str_tokens(&opts.role);
    let fw_tok = opt_str_tokens(&opts.framework);
    let struct_doc = extract_doc(&item.attrs);
    let struct_doc_tok = opt_str_tokens(&struct_doc);

    let bcast_tok = match opts.broadcast {
        BroadcastOpt::All => quote!(::confluid::BroadcastPolicy::All),
        BroadcastOpt::None => quote!(::confluid::BroadcastPolicy::None),
        BroadcastOpt::Declared => quote!(::confluid::BroadcastPolicy::Declared),
    };
    let strict_attrs = opts.strict_attrs;
    let random = opts.random;
    let constant = opts.constant;
    let eager = opts.eager;
    let validate = opts.validate.unwrap_or(true);
    let extra_bcast_attrs = &opts.broadcast_attrs;

    let mut slot_defs = Vec::new();
    let mut field_let_bindings = Vec::new();
    let mut ctor_inits = Vec::new();
    let mut default_ctor_inits = Vec::new();
    let mut all_have_defaults = true;
    let mut get_arms = Vec::new();
    let mut set_arms = Vec::new();
    let mut extra_kwargs_field: Option<Ident> = None;

    match &mut item.fields {
        Fields::Named(named) => {
            for (f_idx, field) in named.named.iter_mut().enumerate() {
                let f_ident = field.ident.clone().expect("named field");
                let f_tmp = format_ident!("__cf_field_{f_idx}");
                let f_name = f_ident.to_string();
                let f_ty = field.ty.clone();
                let doc = extract_doc(&field.attrs);
                let doc_tok = opt_str_tokens(&doc);
                let (f_opts, kept_attrs) = parse_field_opts(&field.attrs)?;
                field.attrs = kept_attrs;

                if f_opts.skip {
                    let init_expr = if let Some(expr) = &f_opts.default_expr {
                        quote!(#expr)
                    } else {
                        quote!(::core::default::Default::default())
                    };
                    field_let_bindings.push(quote!(let #f_tmp: #f_ty = #init_expr;));
                    ctor_inits.push(quote!(#f_ident: #f_tmp));
                    default_ctor_inits.push(quote!(#f_ident: #init_expr));
                    continue;
                }

                if f_opts.extra_kwargs {
                    if extra_kwargs_field.is_some() {
                        return Err(syn::Error::new_spanned(
                            &f_ident,
                            "at most one field may be marked #[confluid(extra_kwargs)]",
                        ));
                    }
                    extra_kwargs_field = Some(f_ident.clone());
                    ctor_inits.push(quote!(#f_ident: __extra_collected));
                    default_ctor_inits.push(quote!(#f_ident: ::indexmap::IndexMap::new()));
                    continue;
                }

                let is_partial = f_opts.partial || is_partial_type(&f_ty);
                let is_mandatory = f_opts.mandatory;
                let is_no_broadcast = f_opts.no_broadcast;
                let ge_tok = opt_f64_tokens(f_opts.ge);
                let le_tok = opt_f64_tokens(f_opts.le);
                let gt_tok = opt_f64_tokens(f_opts.gt);
                let lt_tok = opt_f64_tokens(f_opts.lt);
                let min_len_tok = opt_usize_tokens(f_opts.min_len);
                let max_len_tok = opt_usize_tokens(f_opts.max_len);
                let pat_tok = opt_str_tokens(&f_opts.pattern);

                let constraints_tok = quote! {
                    ::confluid::FieldConstraints {
                        ge: #ge_tok,
                        le: #le_tok,
                        gt: #gt_tok,
                        lt: #lt_tok,
                        min_len: #min_len_tok,
                        max_len: #max_len_tok,
                        pattern: #pat_tok,
                    }
                };

                let (has_default, default_fn_tok, fallback_expr_tok) =
                    if let Some(expr) = &f_opts.default_expr {
                        let dfn = quote! {
                            ::core::option::Option::Some(|| -> ::confluid::Value {
                                let v: #f_ty = #expr;
                                <#f_ty as ::confluid::ConfluidValue>::to_confluid_value(&v)
                            })
                        };
                        (true, dfn, Some(quote!(#expr)))
                    } else if f_opts.use_default_trait {
                        let dfn = quote! {
                            ::core::option::Option::Some(|| -> ::confluid::Value {
                                let v: #f_ty = ::core::default::Default::default();
                                <#f_ty as ::confluid::ConfluidValue>::to_confluid_value(&v)
                            })
                        };
                        (true, dfn, Some(quote!(::core::default::Default::default())))
                    } else {
                        (false, quote!(::core::option::Option::None), None)
                    };

                if !has_default || is_mandatory {
                    all_have_defaults = false;
                }

                slot_defs.push(quote! {
                    ::confluid::SlotSpec {
                        name: #f_name,
                        type_label: <#f_ty as ::confluid::ConfluidValue>::type_label(),
                        has_default: #has_default,
                        default_value: #default_fn_tok,
                        partial: #is_partial,
                        mandatory: #is_mandatory,
                        no_broadcast: #is_no_broadcast,
                        container_kind: <#f_ty as ::confluid::ConfluidValue>::container_kind(),
                        description: #doc_tok,
                        constraints: #constraints_tok,
                        schema_fn: <#f_ty as ::confluid::ConfluidValue>::json_schema,
                    }
                });

                // A mandatory slot with a default is built with it, as Python's `Mandatory[T] = d`
                // is: the mark says the slot must be wired, for the editors that read it.
                let missing_branch = if let Some(fb) = &fallback_expr_tok {
                    quote! { #fb }
                } else if is_mandatory {
                    quote! {
                        return ::core::result::Result::Err(
                            ::confluid::ConfluidError::missing_mandatory(#reg_name, #f_name, __loc)
                        );
                    }
                } else {
                    quote! {
                        return ::core::result::Result::Err(
                            ::confluid::ConfluidError::missing_required(#reg_name, #f_name, __loc)
                        );
                    }
                };

                field_let_bindings.push(quote! {
                    let #f_tmp: #f_ty = match __kwargs.shift_remove(#f_name) {
                        ::core::option::Option::Some(__raw_val) => {
                            let __constraints = #constraints_tok;
                            <#f_ty as ::confluid::ConfluidValue>::from_confluid_field(
                                __raw_val,
                                #reg_name,
                                #f_name,
                                &__constraints,
                                __mode,
                                __loc,
                            )?
                        }
                        ::core::option::Option::None => { #missing_branch }
                    };
                });
                ctor_inits.push(quote!(#f_ident: #f_tmp));

                if let Some(fb) = &fallback_expr_tok {
                    default_ctor_inits.push(quote!(#f_ident: #fb));
                }

                get_arms.push(quote! {
                    #f_name => ::core::option::Option::Some(
                        <#f_ty as ::confluid::ConfluidValue>::to_confluid_value(&self.#f_ident)
                    )
                });
                set_arms.push(quote! {
                    #f_name => {
                        let __constraints = #constraints_tok;
                        self.#f_ident = <#f_ty as ::confluid::ConfluidValue>::from_confluid_field(
                            __val,
                            #reg_name,
                            #f_name,
                            &__constraints,
                            __mode,
                            __loc,
                        )?;
                        ::core::result::Result::Ok(true)
                    }
                });
            }
        }
        Fields::Unit => {}
        Fields::Unnamed(_) => {
            return Err(syn::Error::new_spanned(
                &item.fields,
                "#[configurable] structs must have named fields or be unit structs",
            ));
        }
    }

    let accepts_var_kwargs = extra_kwargs_field.is_some();
    let extra_collect_tok = if extra_kwargs_field.is_some() {
        quote! {
            let mut __extra_collected = ::indexmap::IndexMap::new();
            for (__k, __v) in __kwargs.drain(..) {
                __extra_collected.insert(__k, __v);
            }
        }
    } else {
        quote! {}
    };

    let extra_ref_tok = if let Some(ref ef) = extra_kwargs_field {
        quote!(::core::option::Option::Some(&self.#ef))
    } else {
        quote!(::core::option::Option::None)
    };
    let extra_mut_tok = if let Some(ref ef) = extra_kwargs_field {
        quote!(::core::option::Option::Some(&mut self.#ef))
    } else {
        quote!(::core::option::Option::None)
    };

    let solidify_body = if let Some(ref path) = opts.solidify {
        quote!(#path(self))
    } else {
        quote!(::core::result::Result::Ok(()))
    };

    let trait_cast_arms: Vec<TokenStream2> = opts
        .implements
        .iter()
        .map(|tr| {
            quote! {
                if __trait_type_id == ::core::any::TypeId::of::<dyn #tr>() {
                    let __upcast: ::std::sync::Arc<::std::sync::RwLock<dyn #tr>> = __arc.clone();
                    return ::core::option::Option::Some(
                        ::std::boxed::Box::new(__upcast) as ::std::boxed::Box<dyn ::core::any::Any + Send + Sync>
                    );
                }
            }
        })
        .collect();

    let new_default_impl = if all_have_defaults {
        quote! {
            impl #struct_ident {
                /// Construct with all `#[confluid(default = ...)]` defaults applied.
                pub fn new_default() -> Self {
                    Self {
                        #(#default_ctor_inits),*
                    }
                }
            }
        }
    } else {
        quote! {}
    };

    Ok(quote! {
        #item

        #new_default_impl

        impl ::confluid::Configurable for #struct_ident {
            fn marks() -> ::confluid::Marks {
                ::confluid::Marks {
                    name: #reg_name,
                    module: ::core::module_path!(),
                    file: ::core::file!(),
                    line: ::core::line!(),
                    category: #cat_tok,
                    group: #grp_tok,
                    task: #task_tok,
                    role: #role_tok,
                    framework: #fw_tok,
                    broadcast: #bcast_tok,
                    strict_attrs: #strict_attrs,
                    random: #random,
                    constant: #constant,
                    eager: #eager,
                    validate: #validate,
                    accepts_var_kwargs: #accepts_var_kwargs,
                    broadcast_attrs: &[#(#extra_bcast_attrs),*],
                    description: #struct_doc_tok,
                }
            }

            fn slots() -> ::std::vec::Vec<::confluid::SlotSpec> {
                ::std::vec![#(#slot_defs),*]
            }

            fn from_confluid_kwargs(
                __kwargs: &mut ::indexmap::IndexMap<::std::string::String, ::confluid::Value>,
                __mode: ::confluid::ValidationMode,
                __loc: ::core::option::Option<&::confluid::YamlLoc>,
            ) -> ::core::result::Result<Self, ::confluid::ConfluidError> {
                let __mode = if #validate { __mode } else { ::confluid::ValidationMode::Off };
                #(#field_let_bindings)*
                #extra_collect_tok
                ::core::result::Result::Ok(Self {
                    #(#ctor_inits),*
                })
            }

            fn get_slot(&self, __name: &str) -> ::core::option::Option<::confluid::Value> {
                match __name {
                    #(#get_arms,)*
                    _ => ::core::option::Option::None,
                }
            }

            fn set_slot(
                &mut self,
                __name: &str,
                __val: ::confluid::Value,
                __mode: ::confluid::ValidationMode,
                __loc: ::core::option::Option<&::confluid::YamlLoc>,
            ) -> ::core::result::Result<bool, ::confluid::ConfluidError> {
                let __mode = if #validate { __mode } else { ::confluid::ValidationMode::Off };
                match __name {
                    #(#set_arms,)*
                    _ => ::core::result::Result::Ok(false),
                }
            }

            fn extra_kwargs(&self) -> ::core::option::Option<&::indexmap::IndexMap<::std::string::String, ::confluid::Value>> {
                #extra_ref_tok
            }

            fn extra_kwargs_mut(&mut self) -> ::core::option::Option<&mut ::indexmap::IndexMap<::std::string::String, ::confluid::Value>> {
                #extra_mut_tok
            }

            fn solidify(&mut self) -> ::core::result::Result<(), ::confluid::ConfluidError> {
                #solidify_body
            }

            fn cast_trait_arc(
                __arc: &::std::sync::Arc<::std::sync::RwLock<Self>>,
                __trait_type_id: ::core::any::TypeId,
            ) -> ::core::option::Option<::std::boxed::Box<dyn ::core::any::Any + Send + Sync>> {
                #(#trait_cast_arms)*
                let _ = (__arc, __trait_type_id);
                ::core::option::Option::None
            }
        }

        ::confluid::__private::inventory::submit! {
            ::confluid::RegistrySubmission::for_struct::<#struct_ident>()
        }
    })
}

fn expand_impl(mut item: ItemImpl) -> syn::Result<TokenStream2> {
    let self_ty = (*item.self_ty).clone();
    let mut submissions = Vec::new();

    for impl_item in &mut item.items {
        if let ImplItem::Fn(method) = impl_item {
            let mut is_output = false;
            let mut kept = Vec::new();
            for attr in &method.attrs {
                if attr.path().is_ident("output") {
                    is_output = true;
                } else {
                    kept.push(attr.clone());
                }
            }
            if !is_output {
                continue;
            }
            let doc = extract_doc(&kept);
            let doc_tok = opt_str_tokens(&doc);
            method.attrs = kept;
            let m_name = method.sig.ident.to_string();
            let ret_ty = match &method.sig.output {
                ReturnType::Type(_, ty) => (**ty).clone(),
                ReturnType::Default => {
                    return Err(syn::Error::new_spanned(
                        &method.sig,
                        "#[output] method must have a return type",
                    ));
                }
            };
            submissions.push(quote! {
                ::confluid::__private::inventory::submit! {
                    ::confluid::OutputSubmission {
                        owner_type_id: || ::core::any::TypeId::of::<#self_ty>(),
                        spec: || ::confluid::OutputSpec {
                            name: #m_name,
                            type_label: <#ret_ty as ::confluid::ConfluidValue>::type_label(),
                            description: #doc_tok,
                        },
                    }
                }
            });
        }
    }

    Ok(quote! {
        #item
        #(#submissions)*
    })
}

fn expand_fn(opts: StructOpts, mut item: ItemFn) -> syn::Result<TokenStream2> {
    let fn_ident = item.sig.ident.clone();
    let reg_name = opts.name.unwrap_or_else(|| fn_ident.to_string());
    let derived_cat = match (&opts.category, &opts.task, &opts.role) {
        (Some(c), _, _) => Some(c.clone()),
        (None, Some(t), Some(r)) => Some(format!("{t}_{r}")),
        _ => None,
    };
    let cat_tok = opt_str_tokens(&derived_cat);
    let grp_tok = opt_str_tokens(&opts.group);
    let task_tok = opt_str_tokens(&opts.task);
    let role_tok = opt_str_tokens(&opts.role);
    let fw_tok = opt_str_tokens(&opts.framework);
    let fn_doc = extract_doc(&item.attrs);
    let fn_doc_tok = opt_str_tokens(&fn_doc);
    let bcast_tok = match opts.broadcast {
        BroadcastOpt::All => quote!(::confluid::BroadcastPolicy::All),
        BroadcastOpt::None => quote!(::confluid::BroadcastPolicy::None),
        BroadcastOpt::Declared => quote!(::confluid::BroadcastPolicy::Declared),
    };
    let strict_attrs = opts.strict_attrs;
    let random = opts.random;
    let constant = opts.constant;
    let validate = opts.validate.unwrap_or(true);

    let mut slot_defs = Vec::new();
    let mut arg_extracts = Vec::new();
    let mut call_args = Vec::new();

    for (idx, arg) in item.sig.inputs.iter_mut().enumerate() {
        let FnArg::Typed(pat_ty) = arg else {
            return Err(syn::Error::new_spanned(
                arg,
                "#[configurable] function cannot take `self`",
            ));
        };
        let (f_opts, kept_attrs) = parse_field_opts(&pat_ty.attrs)?;
        pat_ty.attrs = kept_attrs;
        let Pat::Ident(pat_ident) = &*pat_ty.pat else {
            return Err(syn::Error::new_spanned(
                &pat_ty.pat,
                "#[configurable] function arguments must be plain identifiers",
            ));
        };
        let p_name = pat_ident.ident.to_string();
        let p_ty = (*pat_ty.ty).clone();
        let local_var = format_ident!("__arg_{idx}");
        let is_partial = f_opts.partial || is_partial_type(&p_ty);
        let is_mandatory = f_opts.mandatory;
        let is_no_broadcast = f_opts.no_broadcast;
        let ge_tok = opt_f64_tokens(f_opts.ge);
        let le_tok = opt_f64_tokens(f_opts.le);
        let gt_tok = opt_f64_tokens(f_opts.gt);
        let lt_tok = opt_f64_tokens(f_opts.lt);
        let min_len_tok = opt_usize_tokens(f_opts.min_len);
        let max_len_tok = opt_usize_tokens(f_opts.max_len);
        let pat_tok = opt_str_tokens(&f_opts.pattern);
        let constraints_tok = quote! {
            ::confluid::FieldConstraints {
                ge: #ge_tok,
                le: #le_tok,
                gt: #gt_tok,
                lt: #lt_tok,
                min_len: #min_len_tok,
                max_len: #max_len_tok,
                pattern: #pat_tok,
            }
        };

        let (has_default, default_fn_tok, fallback_tok) = if let Some(expr) = &f_opts.default_expr {
            let dfn = quote! {
                ::core::option::Option::Some(|| -> ::confluid::Value {
                    let v: #p_ty = #expr;
                    <#p_ty as ::confluid::ConfluidValue>::to_confluid_value(&v)
                })
            };
            (true, dfn, Some(quote!(#expr)))
        } else if f_opts.use_default_trait {
            let dfn = quote! {
                ::core::option::Option::Some(|| -> ::confluid::Value {
                    let v: #p_ty = ::core::default::Default::default();
                    <#p_ty as ::confluid::ConfluidValue>::to_confluid_value(&v)
                })
            };
            (true, dfn, Some(quote!(::core::default::Default::default())))
        } else {
            (false, quote!(::core::option::Option::None), None)
        };

        slot_defs.push(quote! {
            ::confluid::SlotSpec {
                name: #p_name,
                type_label: <#p_ty as ::confluid::ConfluidValue>::type_label(),
                has_default: #has_default,
                default_value: #default_fn_tok,
                partial: #is_partial,
                mandatory: #is_mandatory,
                no_broadcast: #is_no_broadcast,
                container_kind: <#p_ty as ::confluid::ConfluidValue>::container_kind(),
                description: ::core::option::Option::None,
                constraints: #constraints_tok,
                schema_fn: <#p_ty as ::confluid::ConfluidValue>::json_schema,
            }
        });

        let missing_tok = if let Some(fb) = fallback_tok {
            quote! { #fb }
        } else if is_mandatory {
            quote! {
                return ::core::result::Result::Err(
                    ::confluid::ConfluidError::missing_mandatory(#reg_name, #p_name, __loc)
                );
            }
        } else {
            quote! {
                return ::core::result::Result::Err(
                    ::confluid::ConfluidError::missing_required(#reg_name, #p_name, __loc)
                );
            }
        };

        arg_extracts.push(quote! {
            let #local_var: #p_ty = match __kwargs.shift_remove(#p_name) {
                ::core::option::Option::Some(__raw) => {
                    let __constraints = #constraints_tok;
                    <#p_ty as ::confluid::ConfluidValue>::from_confluid_field(
                        __raw,
                        #reg_name,
                        #p_name,
                        &__constraints,
                        __mode,
                        __loc,
                    )?
                }
                ::core::option::Option::None => { #missing_tok }
            };
        });
        call_args.push(quote!(#local_var));
    }

    let helper_ident = format_ident!("__confluid_fn_entry_{fn_ident}");

    Ok(quote! {
        #item

        #[allow(non_camel_case_types)]
        #[doc(hidden)]
        struct #helper_ident;

        ::confluid::__private::inventory::submit! {
            ::confluid::RegistrySubmission::for_function(
                || ::core::any::TypeId::of::<#helper_ident>(),
                || ::confluid::Marks {
                    name: #reg_name,
                    module: ::core::module_path!(),
                    file: ::core::file!(),
                    line: ::core::line!(),
                    category: #cat_tok,
                    group: #grp_tok,
                    task: #task_tok,
                    role: #role_tok,
                    framework: #fw_tok,
                    broadcast: #bcast_tok,
                    strict_attrs: #strict_attrs,
                    random: #random,
                    constant: #constant,
                    eager: true,
                    validate: #validate,
                    accepts_var_kwargs: false,
                    broadcast_attrs: &[],
                    description: #fn_doc_tok,
                },
                || ::std::vec![#(#slot_defs),*],
                |__kwargs, __mode, __loc| {
                    let __mode = if #validate { __mode } else { ::confluid::ValidationMode::Off };
                    #(#arg_extracts)*
                    let __res = #fn_ident(#(#call_args),*);
                    ::confluid::IntoConfluidOutcome::into_confluid_outcome(__res)
                },
            )
        }
    })
}

/// Register a struct, `impl` block (with `#[output]` methods), or builder `fn` as a Confluid
/// configurable target.
#[proc_macro_attribute]
pub fn configurable(attr: TokenStream, item: TokenStream) -> TokenStream {
    let parsed_item = parse_macro_input!(item as Item);
    let result = match parsed_item {
        Item::Struct(s) => match syn::parse::<StructOpts>(attr) {
            Ok(opts) => expand_struct(opts, s),
            Err(e) => Err(e),
        },
        Item::Impl(imp) => {
            if !attr.is_empty() {
                Err(syn::Error::new(
                    Span::call_site(),
                    "#[configurable] on an `impl` block takes no arguments",
                ))
            } else {
                expand_impl(imp)
            }
        }
        Item::Fn(f) => match syn::parse::<StructOpts>(attr) {
            Ok(opts) => expand_fn(opts, f),
            Err(e) => Err(e),
        },
        other => Err(syn::Error::new_spanned(
            other,
            "#[configurable] may only be applied to a `struct`, `impl` block, or `fn`",
        )),
    };
    match result {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// Marker attribute on methods inside a `#[configurable] impl` block to expose output metadata.
#[proc_macro_attribute]
pub fn output(_attr: TokenStream, item: TokenStream) -> TokenStream {
    item
}
