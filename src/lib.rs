#![allow(non_snake_case)]

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{
    Attribute, Expr, FnArg, ImplItem, ItemImpl, Result, Token, Type, parse_macro_input,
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
            let args = attr.parse_args_with(Punctuated::<Expr, Token![,]>::parse_terminated)?;
            if args.is_empty() || args.len() > 2 {
                return Err(syn::Error::new_spanned(
                    attr,
                    "OnEvent expects an event expression and optional OnEventOptions",
                ));
            }
            let event = args.first().unwrap();
            let options = match args.iter().nth(1) {
                Some(options) => quote!(Some(#options)),
                None => quote!(None),
            };
            Ok(quote!(::event_emitter::OnEvent(#event, #options)))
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
    F: FnMut(&Attribute, &str) -> Result<TokenStream2>,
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
        let method_ident = method.sig.ident.clone();
        let is_listener = method.attrs.iter().any(|attr| {
            attr_name(attr)
                .as_deref()
                .is_some_and(|name| names.contains(&name))
        });
        let typed = if is_listener {
            match payload_annotation(&mut method.sig) {
                Ok(typed) => typed,
                Err(error) => return error.to_compile_error().into(),
            }
        } else {
            false
        };
        let mut retained = Vec::new();
        for attr in method.attrs.drain(..) {
            if attr_name(&attr)
                .as_deref()
                .is_some_and(|attr_name| names.contains(&attr_name))
            {
                let expr = match build_expr(&attr, &method_name) {
                    Ok(expr) => expr,
                    Err(error) => return error.to_compile_error().into(),
                };
                {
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
                        let payload_ref = if asynchronous {
                            quote!(&payload)
                        } else {
                            quote!(payload)
                        };
                        let bind_value = |input: TokenStream2| {
                            if typed {
                                quote!(::event_emitter::event_subscribers_loader::decode_event_payload(#input)?)
                            } else {
                                input
                            }
                        };
                        let args = (parameter_count == 1).then(|| bind_value(payload_ref));
                        let call = if has_receiver {
                            quote!(owner.#method_ident(#args))
                        } else {
                            quote!(#owner_ty::#method_ident(#args))
                        };
                        let scoped_args =
                            (parameter_count == 1).then(|| bind_value(quote!(&payload)));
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

    let (impl_generics, _, where_clause) = item.generics.split_for_impl();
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

        impl #impl_generics #owner_ty #where_clause {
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

fn payload_annotation(signature: &mut syn::Signature) -> Result<bool> {
    let parameter_count = signature.inputs.len() - usize::from(signature.receiver().is_some());
    let valid_receiver = signature
        .receiver()
        .is_none_or(|r| r.reference.is_some() && r.mutability.is_none());
    let mut typed = false;
    for input in &mut signature.inputs {
        let FnArg::Typed(input) = input else { continue };
        let mut retained = Vec::new();
        for attr in std::mem::take(&mut input.attrs) {
            if attr_name(&attr).as_deref() == Some("EventPayload") {
                if typed || parameter_count != 1 || !valid_receiver {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "EventPayload requires a single owned payload parameter and a shared receiver (if present)",
                    ));
                }
                if !matches!(attr.meta, syn::Meta::Path(_)) {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "EventPayload takes no arguments",
                    ));
                }
                typed = true;
            } else {
                retained.push(attr);
            }
        }
        input.attrs = retained;
    }
    Ok(typed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    #[test]
    fn event_payload_marker_is_opt_in_and_removed_from_the_binding() {
        let mut annotated: syn::Signature =
            parse_quote!(async fn attached(&self, #[EventPayload] attachment: Attachment));
        assert!(payload_annotation(&mut annotated).unwrap());
        assert!(!quote!(#annotated).to_string().contains("EventPayload"));
        let mut raw: syn::Signature = parse_quote!(fn attached(&self, args: RawPayload));
        assert!(!payload_annotation(&mut raw).unwrap());
    }

    #[test]
    fn invalid_event_payload_signatures_are_rejected() {
        for mut signature in [
            parse_quote!(fn attach(&self, #[EventPayload] one: One, two: Two)),
            parse_quote!(fn attach(&mut self, #[EventPayload] one: One)),
            parse_quote!(fn attach(#[EventPayload(true)] one: One)),
        ] {
            assert!(payload_annotation(&mut signature).is_err());
        }
    }
}
