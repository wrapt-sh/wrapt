//! The attribute `#[contract]` for the traits of the `-api` crates, used as
//! `#[wrapt_core::contract]`. Its documentation is there.

#![warn(missing_docs)]

use std::collections::BTreeSet;

use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    Attribute, Error, FnArg, GenericArgument, ItemTrait, LitStr, PathArguments, Result, ReturnType,
    Token, TraitItem, Type, TypeParamBound, parse_quote,
};

/// Marks a contract trait. See `wrapt_core::contract`.
#[proc_macro_attribute]
pub fn contract(
    args: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    let mut item = match syn::parse::<ItemTrait>(item) {
        Ok(item) => item,
        Err(error) => return error.into_compile_error().into(),
    };
    let test = expand(args.into(), &mut item).unwrap_or_else(Error::into_compile_error);
    quote!(#item #test).into()
}

/// The reason in `in_process = "reason"`: why a value cannot leave the program.
struct InProcess;

impl syn::parse::Parse for InProcess {
    fn parse(input: syn::parse::ParseStream<'_>) -> Result<Self> {
        let name: syn::Ident = input.parse()?;
        if name != "in_process" {
            return Err(Error::new(
                name.span(),
                "expected `in_process = \"reason\"`",
            ));
        }
        input.parse::<Token![=]>()?;
        let reason: LitStr = input.parse()?;
        if reason.value().trim().is_empty() {
            return Err(Error::new(reason.span(), "say why"));
        }
        Ok(Self)
    }
}

fn expand(args: TokenStream, item: &mut ItemTrait) -> Result<TokenStream> {
    let mut checks = Vec::new();
    let mut seen = BTreeSet::new();
    let whole = if args.is_empty() {
        None
    } else {
        Some(syn::parse2::<InProcess>(args)?)
    };
    for member in &mut item.items {
        let TraitItem::Fn(method) = member else {
            if whole.is_none() {
                return Err(Error::new(
                    member.span(),
                    "a contract that can be called from another program has only methods",
                ));
            }
            continue;
        };
        let here = take_in_process(&mut method.attrs)?;
        if here.is_some() && whole.is_some() {
            return Err(Error::new(
                method.sig.ident.span(),
                "the whole trait says it already",
            ));
        }
        if here.is_some() || whole.is_some() {
            continue;
        }
        if !method.sig.generics.params.iter().all(is_lifetime) {
            return Err(local(&method.sig.generics));
        }
        let name = format!("{}::{}", item.ident, method.sig.ident);
        let mut sent = Vec::new();
        for input in &mut method.sig.inputs {
            let FnArg::Typed(input) = input else {
                continue;
            };
            let here = take_in_process(&mut input.attrs)?;
            let sent_as = take(&mut input.attrs, "sent_as");
            let samples = take(&mut input.attrs, "samples");
            if here.is_some() {
                continue;
            }
            let ty = match sent_as {
                Some(attr) => Some(attr.parse_args()?),
                None => owned(&input.ty)?,
            };
            let (Some(ty), Some(samples)) = (&ty, samples) else {
                sent.extend(ty);
                continue;
            };
            let samples: TokenStream = samples.parse_args()?;
            checks.push(quote_spanned! {ty.span()=>
                ::wrapt_core::samples::check_all::<#ty>(#name, ::std::vec![#samples]);
            });
        }
        if let ReturnType::Type(_, output) = &method.sig.output {
            sent.extend(parts(output)?);
        }
        for ty in sent {
            if !seen.insert(ty.to_token_stream().to_string()) {
                continue;
            }
            // At the place of the type, so that the compiler's error points to it.
            checks.push(quote_spanned! {ty.span()=>
                ::wrapt_core::samples::check::<#ty>(#name);
            });
        }
    }
    if checks.is_empty() {
        return Ok(TokenStream::new());
    }
    let test = format_ident!(
        "values_of_{}_can_be_sent",
        snake(&item.ident.to_string()),
        span = Span::call_site()
    );
    Ok(quote! {
        #[cfg(test)]
        #[test]
        fn #test() {
            #(#checks)*
        }
    })
}

fn is_lifetime(param: &syn::GenericParam) -> bool {
    matches!(param, syn::GenericParam::Lifetime(_))
}

/// Removes an attribute of the contract from a method or an argument: the compiler does not know
/// it.
fn take(attrs: &mut Vec<Attribute>, name: &str) -> Option<Attribute> {
    let at = attrs.iter().position(|a| a.path().is_ident(name))?;
    Some(attrs.remove(at))
}

fn take_in_process(attrs: &mut Vec<Attribute>) -> Result<Option<InProcess>> {
    take(attrs, "in_process")
        .map(|attr| syn::parse2(attr.meta.to_token_stream()))
        .transpose()
}

fn local(tokens: &impl ToTokens) -> Error {
    Error::new_spanned(
        tokens,
        "this cannot be sent to another program: use a type that can be written as JSON, or say \
         `#[in_process = \"why\"]` on the argument or the method (`#[contract(in_process = \"why\")]` \
         on the trait)",
    )
}

/// The types in a returned value: both of a `Result`, the output of a future.
fn parts(ty: &Type) -> Result<Vec<Type>> {
    if let Type::Path(path) = ty
        && let Some(last) = path.path.segments.last()
    {
        let args = generics(&last.arguments);
        match (last.ident.to_string().as_str(), args.as_slice()) {
            ("Result", args) if args.len() == 2 => {
                let mut out = parts(&args[0])?;
                out.extend(parts(&args[1])?);
                return Ok(out);
            }
            ("BoxFuture", [output]) => return parts(output),
            _ => {}
        }
    }
    if let Type::ImplTrait(future) = ty
        && let Some(output) = output_of(future)
    {
        return parts(&output);
    }
    Ok(owned(ty)?.into_iter().collect())
}

/// The output of an `impl Future<Output = T>`.
fn output_of(ty: &syn::TypeImplTrait) -> Option<Type> {
    ty.bounds.iter().find_map(|bound| {
        let TypeParamBound::Trait(bound) = bound else {
            return None;
        };
        let last = bound.path.segments.last().filter(|s| s.ident == "Future")?;
        let PathArguments::AngleBracketed(args) = &last.arguments else {
            return None;
        };
        args.args.iter().find_map(|arg| match arg {
            GenericArgument::AssocType(output) if output.ident == "Output" => {
                Some(output.ty.clone())
            }
            _ => None,
        })
    })
}

fn generics(args: &PathArguments) -> Vec<Type> {
    match args {
        PathArguments::AngleBracketed(args) => args
            .args
            .iter()
            .filter_map(|arg| match arg {
                GenericArgument::Type(ty) => Some(ty.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The type that the other program reads for `ty`: `String` for `&str`, `Vec<T>` for `&[T]`.
/// `None` for what is not sent as a value: the caller (`&Ctx`), its database transaction
/// (`&mut dyn Any`) and `()`.
fn owned(ty: &Type) -> Result<Option<Type>> {
    match ty {
        Type::Reference(reference) => Ok(match reference.elem.as_ref() {
            inner if reference.mutability.is_some() && is_any(inner) => None,
            Type::Slice(slice) => {
                let item = owned(&slice.elem)?.ok_or_else(|| local(ty))?;
                Some(parse_quote!(::std::vec::Vec<#item>))
            }
            inner => owned(inner)?,
        }),
        Type::Path(path) if path.qself.is_none() => {
            let mut path = path.clone();
            let Some(last) = path.path.segments.last_mut() else {
                return Err(local(ty));
            };
            match last.ident.to_string().as_str() {
                "str" => return Ok(Some(parse_quote!(::std::string::String))),
                "Ctx" => return Ok(None),
                "Self" => return Err(local(ty)),
                "Arc" | "Box" | "Cow" => {
                    if let [inner] = generics(&last.arguments).as_slice() {
                        return owned(inner);
                    }
                }
                _ => {}
            }
            if let PathArguments::AngleBracketed(args) = &mut last.arguments {
                let mut kept: Punctuated<GenericArgument, Token![,]> = Punctuated::new();
                for arg in &args.args {
                    kept.push(match arg {
                        GenericArgument::Type(inner) => {
                            let unit = || parse_quote!(());
                            GenericArgument::Type(owned(inner)?.unwrap_or_else(unit))
                        }
                        GenericArgument::Lifetime(_) => parse_quote!('static),
                        other => other.clone(),
                    });
                }
                args.args = kept;
            }
            Ok(Some(Type::Path(path)))
        }
        Type::Tuple(tuple) if tuple.elems.is_empty() => Ok(None),
        Type::Tuple(tuple) => {
            let mut items = Vec::new();
            for item in &tuple.elems {
                items.push(owned(item)?.ok_or_else(|| local(ty))?);
            }
            Ok(Some(parse_quote!((#(#items,)*))))
        }
        Type::Array(_) => Ok(Some(ty.clone())),
        Type::Paren(inner) => owned(&inner.elem),
        Type::Group(inner) => owned(&inner.elem),
        _ => Err(local(ty)),
    }
}

/// `dyn Any + Send`: what a transaction is called in a contract, which knows no database.
fn is_any(ty: &Type) -> bool {
    match ty {
        Type::Paren(inner) => is_any(&inner.elem),
        Type::TraitObject(object) => object.bounds.iter().any(|bound| {
            matches!(bound, TypeParamBound::Trait(bound)
                if bound.path.segments.last().is_some_and(|s| s.ident == "Any"))
        }),
        _ => false,
    }
}

fn snake(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.char_indices() {
        if c.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(c.to_lowercase());
    }
    out
}
