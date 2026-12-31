//! The two halves of a contract that another program answers: `#[contract(remote = "name")]`.
//! What they do is described at `wrapt_core::remote`.

use proc_macro2::{TokenStream, TokenTree};
use quote::{ToTokens, format_ident, quote};
use syn::spanned::Spanned;
use syn::{
    Attribute, Error, FnArg, GenericArgument, Ident, ItemTrait, LitStr, Pat, PathArguments, Result,
    ReturnType, Type,
};

use crate::{generics, owned, snake};

/// One argument of a method, without the attributes of the contract.
pub(crate) struct Argument {
    pub name: Ident,
    pub ty: Type,
    pub sent_as: Option<Type>,
}

/// One method of the trait.
pub(crate) struct Method {
    pub name: Ident,
    pub docs: Vec<Attribute>,
    pub arguments: Vec<Argument>,
    pub output: ReturnType,
    /// Why another program cannot answer it: the method says so itself.
    pub local: bool,
    pub has_body: bool,
    pub is_async: bool,
}

/// The name of an argument as it travels: `_user` in a default body is `user`.
pub(crate) fn argument(pattern: &Pat) -> Option<Ident> {
    let Pat::Ident(pattern) = pattern else {
        return None;
    };
    let text = pattern.ident.to_string();
    let text = text.trim_start_matches('_');
    (!text.is_empty()).then(|| Ident::new(text, pattern.ident.span()))
}

/// The client and the server's half of `item`.
pub(crate) fn halves(item: &ItemTrait, name: &LitStr, methods: &[Method]) -> Result<TokenStream> {
    if !item.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &item.generics,
            "a contract with parameters has no name of its own on the way to another program",
        ));
    }
    let mut asked = Vec::new();
    let mut served = Vec::new();
    let mut names = Vec::new();
    let mut whole = true;
    for method in methods {
        if method.local {
            whole &= method.has_body;
            continue;
        }
        if !method.is_async {
            return Err(Error::new(
                method.name.span(),
                "another program answers this method, and that takes a while: make it `async`, or \
                 say `#[in_process = \"why\"]` on it",
            ));
        }
        names.push(method.name.to_string());
        asked.push(method);
        served.push(served_method(method)?);
    }
    let (vis, ident) = (&item.vis, &item.ident);
    let client = format_ident!("Remote{ident}");
    let serve = format_ident!("serve_{}", snake(&ident.to_string()));
    let client_docs = format!(
        "[`{ident}`] answered by another program. {}",
        if whole {
            "Made by `wrapt_core::contract`."
        } else {
            "Made by `wrapt_core::contract`. Some methods of the trait work in one program only, so \
             this type has the others under the same names, and does not implement the trait."
        }
    );
    let serve_docs = format!(
        "Answers a call of [`{client}`] with `service`: the method and its arguments as they came."
    );
    let functions = asked
        .iter()
        .map(|method| asked_method(method, !whole))
        .collect::<Result<Vec<_>>>()?;
    let functions = if whole {
        let adapter = item
            .attrs
            .iter()
            .filter(|a| {
                a.path()
                    .segments
                    .last()
                    .is_some_and(|s| s.ident == "async_trait")
            })
            .collect::<Vec<_>>();
        quote!(#(#adapter)* impl #ident for #client { #(#functions)* })
    } else {
        quote!(impl #client { #(#functions)* })
    };
    Ok(quote! {
        #[doc = #client_docs]
        #[derive(Clone)]
        #vis struct #client(::std::sync::Arc<dyn ::wrapt_core::remote::Carrier>);

        impl #client {
            /// The name of the contract on the way.
            pub const CONTRACT: &'static str = #name;
            /// The methods that another program can answer.
            pub const METHODS: &'static [&'static str] = &[#(#names),*];

            /// The contract as `carrier` brings it.
            #[must_use]
            pub fn new(carrier: ::std::sync::Arc<dyn ::wrapt_core::remote::Carrier>) -> Self {
                Self(carrier)
            }
        }

        #functions

        #[doc = #serve_docs]
        ///
        /// # Errors
        /// There is no such method, or the arguments are not its own.
        #vis async fn #serve(
            service: &dyn #ident,
            cx: &::wrapt_core::Ctx,
            method: &str,
            arguments: &[u8],
        ) -> ::core::result::Result<::std::vec::Vec<u8>, ::wrapt_core::remote::Unserved> {
            let _ = (service, cx);
            #[allow(unused_mut, unused_variables)]
            let mut given = ::wrapt_core::remote::Given::read(arguments)?;
            match method {
                #(#served)*
                _ => ::core::result::Result::Err(::wrapt_core::remote::Unserved::NoSuchMethod),
            }
        }
    })
}

/// The method of the client: it sends its arguments by name.
fn asked_method(method: &Method, inherent: bool) -> Result<TokenStream> {
    let ReturnType::Type(_, output) = &method.output else {
        return Err(no_result(&method.name));
    };
    if !is_result(output) {
        return Err(no_result(output));
    }
    if borrows(output) {
        return Err(Error::new_spanned(
            output,
            "the answer of another program belongs to nobody here: return an owned type",
        ));
    }
    let name = &method.name;
    let text = name.to_string();
    let inputs = method.arguments.iter().map(|argument| {
        let (name, ty) = (&argument.name, &argument.ty);
        quote!(#name: #ty)
    });
    let cx = method
        .arguments
        .iter()
        .find(|argument| is_ctx(&argument.ty))
        .map_or_else(
            || quote!(::core::option::Option::None),
            |argument| {
                let name = &argument.name;
                quote!(::core::option::Option::Some(#name))
            },
        );
    let sent = method
        .arguments
        .iter()
        .filter(|argument| !is_ctx(&argument.ty))
        .map(|argument| {
            let name = &argument.name;
            let text = name.to_string();
            quote!(.with(#text, &#name))
        });
    let (docs, vis) = if inherent {
        let docs = &method.docs;
        (
            quote!(#(#docs)* #[doc = ""] #[doc = "# Errors\nThose of the contract."]),
            quote!(pub),
        )
    } else {
        (quote!(), quote!())
    };
    Ok(quote! {
        #docs
        #vis async fn #name(&self, #(#inputs),*) -> #output {
            let arguments = ::wrapt_core::remote::Arguments::new() #(#sent)*;
            ::wrapt_core::remote::ask(&*self.0, Self::CONTRACT, #text, #cx, arguments).await
        }
    })
}

/// The arm of the server's half: it reads the arguments and calls the service.
fn served_method(method: &Method) -> Result<TokenStream> {
    let name = &method.name;
    let text = name.to_string();
    let mut read = Vec::new();
    let mut passed = Vec::new();
    for argument in &method.arguments {
        if is_ctx(&argument.ty) {
            passed.push(quote!(cx));
            continue;
        }
        // Not the name in the trait: it could be one that this function uses itself.
        let (name, text) = (
            format_ident!("argument_{}", argument.name),
            argument.name.to_string(),
        );
        let ty = match &argument.sent_as {
            Some(ty) => ty.clone(),
            None => owned(&argument.ty)?.ok_or_else(|| cannot_lend(&argument.ty))?,
        };
        read.push(quote!(let #name: #ty = given.take(#text)?;));
        passed.push(lent(&name, argument)?);
    }
    Ok(quote! {
        #text => {
            #(#read)*
            ::wrapt_core::remote::answer(service.#name(#(#passed),*).await)
        }
    })
}

/// How the owned value `name` is passed as the argument that the method takes.
fn lent(name: &Ident, argument: &Argument) -> Result<TokenStream> {
    let ty = plain(&argument.ty);
    if argument.sent_as.is_some() {
        return Ok(if matches!(ty, Type::Reference(_)) {
            quote!(&::core::convert::From::from(&#name))
        } else {
            quote!(::core::convert::From::from(&#name))
        });
    }
    match ty {
        Type::Reference(reference) => match plain(&reference.elem) {
            Type::Slice(slice) if is_str_reference(&slice.elem) => Ok(quote! {
                &#name.iter().map(::std::string::String::as_str).collect::<::std::vec::Vec<_>>()
            }),
            elem if borrows(elem) || is_holder(elem) => Err(cannot_lend(ty)),
            _ => Ok(quote!(&#name)),
        },
        Type::Path(path) if is_holder(ty) => {
            let held = path
                .path
                .segments
                .last()
                .map(|last| generics(&last.arguments));
            match held.as_deref() {
                Some([inner]) if !borrows(inner) => Ok(quote!(#name.into())),
                _ => Err(cannot_lend(ty)),
            }
        }
        Type::Path(path) if borrows(ty) => {
            let Some(last) = path.path.segments.last().filter(|s| s.ident == "Option") else {
                return Err(cannot_lend(ty));
            };
            let PathArguments::AngleBracketed(args) = &last.arguments else {
                return Err(cannot_lend(ty));
            };
            let Some(GenericArgument::Type(Type::Reference(inner))) = args.args.first() else {
                return Err(cannot_lend(ty));
            };
            match plain(&inner.elem) {
                elem if borrows(elem) || is_holder(elem) => Err(cannot_lend(ty)),
                Type::Slice(_) => Ok(quote!(#name.as_deref())),
                Type::Path(path) if path.path.is_ident("str") => Ok(quote!(#name.as_deref())),
                _ => Ok(quote!(#name.as_ref())),
            }
        }
        _ if borrows(ty) => Err(cannot_lend(ty)),
        _ => Ok(quote!(#name)),
    }
}

fn no_result(tokens: &impl ToTokens) -> Error {
    Error::new_spanned(
        tokens,
        "another program may not answer: return a `Result` whose error can be made from \
         `wrapt_core::remote::Lost`",
    )
}

fn cannot_lend(ty: &Type) -> Error {
    Error::new_spanned(
        ty,
        "the other program holds an owned value and cannot lend it as this type: take `&T`, \
         `&[T]`, `&str`, `&[&str]` or an owned type, or say `#[sent_as(Type)]` with \
         `impl From<&Type>` for it",
    )
}

/// Without the brackets and groups around it.
fn plain(ty: &Type) -> &Type {
    match ty {
        Type::Paren(inner) => plain(&inner.elem),
        Type::Group(inner) => plain(&inner.elem),
        _ => ty,
    }
}

fn last_name(ty: &Type) -> Option<String> {
    let Type::Path(path) = plain(ty) else {
        return None;
    };
    Some(path.path.segments.last()?.ident.to_string())
}

fn is_ctx(ty: &Type) -> bool {
    matches!(plain(ty), Type::Reference(reference)
        if last_name(&reference.elem).as_deref() == Some("Ctx"))
}

fn is_result(ty: &Type) -> bool {
    last_name(ty).as_deref() == Some("Result")
}

/// `Arc`, `Box` and `Cow` travel as what they hold.
fn is_holder(ty: &Type) -> bool {
    matches!(last_name(ty).as_deref(), Some("Arc" | "Box" | "Cow"))
}

fn is_str_reference(ty: &Type) -> bool {
    matches!(plain(ty), Type::Reference(reference)
        if last_name(&reference.elem).as_deref() == Some("str"))
}

/// Whether there is a reference or a lifetime anywhere in `ty`.
fn borrows(ty: &Type) -> bool {
    fn any(tokens: TokenStream) -> bool {
        tokens.into_iter().any(|token| match token {
            TokenTree::Punct(punct) => matches!(punct.as_char(), '&' | '\''),
            TokenTree::Group(group) => any(group.stream()),
            _ => false,
        })
    }
    any(ty.to_token_stream())
}

/// The arguments of a method, for the two halves. Called before the attributes are taken away.
pub(crate) fn typed(input: &FnArg, sent_as: Option<Type>) -> Result<Option<Argument>> {
    let FnArg::Typed(input) = input else {
        return Ok(None);
    };
    let name = argument(&input.pat).ok_or_else(|| {
        Error::new(
            input.pat.span(),
            "an argument travels by its name: give it one",
        )
    })?;
    Ok(Some(Argument {
        name,
        ty: (*input.ty).clone(),
        sent_as,
    }))
}
