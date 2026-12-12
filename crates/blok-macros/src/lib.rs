//! Macros of the `blok` crate: workflows written as Rust code that compile to the same graph a
//! workflow file holds, and nodes whose contracts come from their Rust types.
mod check;
mod lower;
mod node;
mod shape;
mod workflow;

use proc_macro::TokenStream;
use syn::{DeriveInput, ItemFn, parse_macro_input};

/// A durable workflow: steps, `if`, `parallel!`, `for`, waits and `fail`, checked by rustc and
/// run by the engine as a graph. See the `blok` crate.
#[proc_macro_attribute]
pub fn workflow(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemFn);
    workflow::expand(attr.into(), &item)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// A node that runs inside the engine's process, with its contract taken from its types.
#[proc_macro_attribute]
pub fn node(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemFn);
    node::expand(attr.into(), &item)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// The closed JSON schema of a struct, for a node's contract.
#[proc_macro_derive(Shape)]
pub fn shape(item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    shape::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
