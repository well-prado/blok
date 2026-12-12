//! The copy of a workflow body that rustc type-checks and that never runs. A workflow passes
//! the same field to many steps, which moves it twice in plain Rust; here every read becomes
//! `val(&read, never)`, a copy that type-checks and cannot be called (`Never` has no value).
use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit_mut::{self, VisitMut};
use syn::{Expr, ExprPath, FieldValue, ItemFn, Macro, Token};

struct Reads;

fn is_read(expr: &Expr) -> bool {
    match expr {
        Expr::Field(_) => true,
        Expr::Path(ExprPath {
            path, qself: None, ..
        }) => path
            .get_ident()
            .and_then(|i| i.to_string().chars().next())
            .is_some_and(|c| c.is_lowercase() || c == '_'),
        _ => false,
    }
}

impl VisitMut for Reads {
    fn visit_expr_mut(&mut self, expr: &mut Expr) {
        if is_read(expr) {
            let span = expr.span();
            let read = &*expr;
            *expr = syn::parse_quote_spanned!(span=> ::blok::__private::val(&#read, __blok_never));
            return;
        }
        match expr {
            // A callee is a function, not a read: `step(..)`, `Ok(..)`.
            Expr::Call(call) => call
                .args
                .iter_mut()
                .for_each(|arg| self.visit_expr_mut(arg)),
            _ => visit_mut::visit_expr_mut(self, expr),
        }
    }

    fn visit_field_value_mut(&mut self, field: &mut FieldValue) {
        // `Input { id }` reads `id`: spell it `id: id` so the read can be wrapped.
        if field.colon_token.is_none() {
            field.colon_token = Some(Token![:](field.member.span()));
        }
        self.visit_expr_mut(&mut field.expr);
    }

    fn visit_macro_mut(&mut self, mac: &mut Macro) {
        let named = |n: &str| mac.path.segments.last().is_some_and(|s| s.ident == n);
        if !(named("parallel") || named("vec")) {
            return;
        }
        if let Ok(mut args) = mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated) {
            args.iter_mut().for_each(|arg| self.visit_expr_mut(arg));
            mac.tokens = quote!(#args);
        }
    }
}

/// The workflow fn, renamed and with its reads wrapped, inside a block no code can reach.
pub(crate) fn typecheck(item: &ItemFn) -> TokenStream {
    let mut item = item.clone();
    Reads.visit_block_mut(&mut item.block);
    item.sig.ident = format_ident!("__blok_typecheck", span = item.sig.ident.span());
    item.sig
        .inputs
        .push(syn::parse_quote!(__blok_never: ::blok::__private::Never));
    item.attrs.clear();
    item.vis = syn::Visibility::Inherited;
    let span = item.sig.span();
    quote_spanned! {span=>
        const _: () = {
            #[allow(unused, unreachable_code, clippy::all, clippy::pedantic)]
            #item
        };
    }
}
