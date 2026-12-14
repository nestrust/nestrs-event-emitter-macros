#![allow(non_snake_case)]

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::parse::Parser;
use syn::{
    Attribute, Expr, ExprLit, ImplItem, ItemImpl, Lit, Meta, Token, Type, parse_macro_input,
    punctuated::Punctuated,
};

#[proc_macro_attribute]
pub fn EventSubscriber(_args: TokenStream, input: TokenStream) -> TokenStream {
    collect_method_decorators(
        input,
        &["OnEvent"],
        "event_listener_metadata",
        quote!(::event_emitter::OnEventMetadata),
        |attr, _method_name| {
            let args = attr_args(attr);
            let event = args.first().and_then(lit_string)?;
            let options = match args.get(1) {
                Some(options) => quote!(Some(#options)),
                None => quote!(None),
            };
            Some(quote!(::event_emitter::OnEvent(#event, #options)))
        },
    )
}

fn collect_method_decorators<F>(
    input: TokenStream,
    names: &[&str],
    fn_name: &str,
    metadata_ty: TokenStream2,
    mut build_expr: F,
) -> TokenStream
where
    F: FnMut(&Attribute, &str) -> Option<TokenStream2>,
{
    let mut item = parse_macro_input!(input as ItemImpl);
    let owner_ty = match item.self_ty.as_ref() {
        Type::Path(path) => path,
        _ => {
            return syn::Error::new_spanned(&item.self_ty, "decorator can only decorate impl Type")
                .to_compile_error()
                .into();
        }
    };
    let generated_fn = syn::Ident::new(fn_name, proc_macro2::Span::call_site());
    let mut entries = Vec::new();
    let mut bindings = Vec::new();
    let mut scoped_bindings = Vec::new();
    for impl_item in item.items.iter_mut() {
        let ImplItem::Fn(method) = impl_item else {
            continue;
        };
        let method_name = method.sig.ident.to_string();
        let method_ident = &method.sig.ident;
        let mut retained = Vec::new();
        for attr in method.attrs.drain(..) {
            if attr_name(&attr)
                .as_deref()
                .is_some_and(|attr_name| names.iter().any(|name| attr_name == *name))
            {
                if let Some(expr) = build_expr(&attr, &method_name) {
                    entries.push(quote!((#method_name, #expr)));
                    let has_receiver = method.sig.receiver().is_some();
                    let parameter_count = method.sig.inputs.len() - usize::from(has_receiver);
                    if parameter_count <= 1
                        && method
                            .sig
                            .receiver()
                            .is_none_or(|r| r.reference.is_some() && r.mutability.is_none())
                    {
                        let asynchronous = method.sig.asyncness.is_some();
                        let payload = if asynchronous {
                            quote!(&payload)
                        } else {
                            quote!(payload)
                        };
                        let args = (parameter_count == 1).then_some(payload);
                        let call = if has_receiver {
                            quote!(owner.#method_ident(#args))
                        } else {
                            quote!(#owner_ty::#method_ident(#args))
                        };
                        let scoped_args = (parameter_count == 1).then(|| quote!(&payload));
                        let scoped_call = if has_receiver {
                            quote!(owner.#method_ident(#scoped_args))
                        } else {
                            quote!(#owner_ty::#method_ident(#scoped_args))
                        };
                        let await_scoped = asynchronous.then(|| quote!(.await));
                        scoped_bindings.push(quote! {
                            loader.add_listener(::event_emitter::EventListener::new_contextual(#expr, {
                                let scoped = scoped.clone();
                                move |payload, context| {
                                    let scoped = scoped.clone();
                                    async move {
                                        use ::event_emitter::EventSubscriberError;
                                        let (instance, _context) = scoped.resolve(&payload, context).await?;
                                        let owner = instance.downcast::<#owner_ty>()
                                            .map_err(|_| EventSubscriberError::Listener("invalid scoped event subscriber".into()))?;
                                        let _ = (&owner, &payload);
                                        ::event_emitter::event_subscribers_loader::ListenerResult::into_listener_result(#scoped_call #await_scoped)
                                    }
                                }
                            }));
                        });
                        if asynchronous {
                            bindings.push(quote! {
                                loader.add_listener(::event_emitter::EventListener::new_async(#expr, {
                                    let owner = owner.clone();
                                    move |payload| {
                                        let owner = owner.clone();
                                        async move {
                                            let _ = (&owner, &payload);
                                            ::event_emitter::event_subscribers_loader::ListenerResult::into_listener_result(#call.await)
                                        }
                                    }
                                }));
                            });
                        } else {
                            bindings.push(quote! {
                            loader.add_listener(::event_emitter::EventListener::new(#expr, {
                                let owner = owner.clone();
                                move |payload| {
                                    let _ = (&owner, payload);
                                    ::event_emitter::event_subscribers_loader::ListenerResult::into_listener_result(#call)
                                }
                            }));
                            });
                        }
                    }
                }
            } else {
                retained.push(attr);
            }
        }
        method.attrs = retained;
    }

    let registration = (!bindings.is_empty() && item.generics.params.is_empty()).then(|| {
        quote! {
            ::event_emitter::inventory::submit! {
                ::event_emitter::event_subscribers_loader::SubscriberRegistration {
                    owner: || ::std::any::TypeId::of::<#owner_ty>(),
                    bind: |instance, loader| {
                        if let Ok(owner) = instance.downcast::<#owner_ty>() {
                            #(#bindings)*
                        }
                    },
                    bind_scoped: |scoped, loader| { #(#scoped_bindings)* },
                }
            }
        }
    });
    quote! {
        #item
        #registration

        impl #owner_ty {
            pub fn #generated_fn() -> Vec<(&'static str, #metadata_ty)> {
                vec![#(#entries),*]
            }
        }
    }
    .into()
}

fn attr_name(attr: &Attribute) -> Option<String> {
    attr.path()
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
}

fn attr_args(attr: &Attribute) -> Vec<Expr> {
    let Meta::List(list) = &attr.meta else {
        return Vec::new();
    };
    Punctuated::<Expr, Token![,]>::parse_terminated
        .parse2(list.tokens.clone())
        .map(|items| items.into_iter().collect())
        .unwrap_or_default()
}

fn lit_string(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Str(value),
            ..
        }) => Some(value.value()),
        _ => None,
    }
}
