//! Blok workflows and nodes written in Rust.
//!
//! A `#[workflow]` is an `async fn` that reads like durable code (`step(..).await?`, `if`,
//! `parallel!`, `for`, `wait_for`, `sleep`, `fail`) and compiles to the same graph a workflow
//! file holds: the engine runs the graph, checks it before it runs, and never runs the body.
//! A `#[node]` runs inside the engine's process, its contract taken from its Rust types.
//!
//! ```
//! # use blok::prelude::*;
//! # use serde::{Deserialize, Serialize};
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Cart { items: Vec<String>, cents: i64 }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Order { id: String, total: i64 }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Review { order: String }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Verdict { ok: bool }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Placed { order: String }
//! # #[node(id = "shop/create-order@1")]
//! # async fn create_order(input: Cart) -> Result<Order, NodeError> {
//! #     Ok(Order { id: "ord-1".into(), total: input.cents })
//! # }
//! # #[node(id = "risk/fraud-check@1")]
//! # fn fraud_check(input: Review) -> Verdict {
//! #     Verdict { ok: !input.order.is_empty() }
//! # }
//! #[workflow(http = "POST /orders")]
//! async fn place(request: Request<Cart>) -> Flow<Placed> {
//!     let order = step(create_order, Cart { items: request.body.items, cents: request.body.cents }).await?;
//!     if order.total > 1000 {
//!         let review = step(fraud_check, Review { order: order.id }).await?;
//!     }
//!     Ok(Placed { order: order.id })
//! }
//! ```
//!
//! rustc checks the body: a field that does not exist does not compile,
//!
//! ```compile_fail,E0609
//! # use blok::prelude::*;
//! # use serde::{Deserialize, Serialize};
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Cart { items: Vec<String>, cents: i64 }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Order { id: String, total: i64 }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Review { order: String }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Verdict { ok: bool }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Placed { order: String }
//! # #[node(id = "shop/create-order@1")]
//! # async fn create_order(input: Cart) -> Result<Order, NodeError> {
//! #     Ok(Order { id: "ord-1".into(), total: input.cents })
//! # }
//! # #[node(id = "risk/fraud-check@1")]
//! # fn fraud_check(input: Review) -> Verdict {
//! #     Verdict { ok: !input.order.is_empty() }
//! # }
//! #[workflow(http = "POST /orders")]
//! async fn place(request: Request<Cart>) -> Flow<Placed> {
//!     let order = step(create_order, Cart { items: request.body.items, cents: request.body.cents }).await?;
//!     if order.total > 1000 {
//!         let review = step(fraud_check, Review { order: order.idd }).await?;
//!     }
//!     Ok(Placed { order: order.id })
//! }
//! ```
//!
//! nor does a step given another node's input,
//!
//! ```compile_fail,E0308
//! # use blok::prelude::*;
//! # use serde::{Deserialize, Serialize};
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Cart { items: Vec<String>, cents: i64 }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Order { id: String, total: i64 }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Review { order: String }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Verdict { ok: bool }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Placed { order: String }
//! # #[node(id = "shop/create-order@1")]
//! # async fn create_order(input: Cart) -> Result<Order, NodeError> {
//! #     Ok(Order { id: "ord-1".into(), total: input.cents })
//! # }
//! # #[node(id = "risk/fraud-check@1")]
//! # fn fraud_check(input: Review) -> Verdict {
//! #     Verdict { ok: !input.order.is_empty() }
//! # }
//! #[workflow(http = "POST /orders")]
//! async fn place(request: Request<Cart>) -> Flow<Placed> {
//!     let order = step(create_order, Cart { items: request.body.items, cents: request.body.cents }).await?;
//!     if order.total > 1000 {
//!         let review = step(fraud_check, Cart { items: order.id, cents: 1 }).await?;
//!     }
//!     Ok(Placed { order: order.id })
//! }
//! ```
//!
//! and the macro refuses code that is not a step, a wait, a condition or a loop: it belongs in a
//! node, where it runs once and its output is kept.
//!
//! ```compile_fail
//! # use blok::prelude::*;
//! # use serde::{Deserialize, Serialize};
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Cart { items: Vec<String>, cents: i64 }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Order { id: String, total: i64 }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Review { order: String }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Verdict { ok: bool }
//! # #[derive(Serialize, Deserialize, Shape)]
//! # struct Placed { order: String }
//! # #[node(id = "shop/create-order@1")]
//! # async fn create_order(input: Cart) -> Result<Order, NodeError> {
//! #     Ok(Order { id: "ord-1".into(), total: input.cents })
//! # }
//! # #[node(id = "risk/fraud-check@1")]
//! # fn fraud_check(input: Review) -> Verdict {
//! #     Verdict { ok: !input.order.is_empty() }
//! # }
//! #[workflow(http = "POST /orders")]
//! async fn place(request: Request<Cart>) -> Flow<Placed> {
//!     let order = step(create_order, Cart { items: request.body.items, cents: request.body.cents }).await?;
//!     let now = std::time::Instant::now();
//!     if order.total > 1000 {
//!         let review = step(fraud_check, Review { order: order.id }).await?;
//!     }
//!     Ok(Placed { order: order.id })
//! }
//! ```
mod flow;
mod node;
mod shape;

#[doc(hidden)]
pub mod __private;

pub use blok_domain::BlokError;
pub use blok_engine::NodeContext as Ctx;
pub use blok_macros::{Shape, node, workflow};
pub use flow::{
    Auth, Fail, Flow, FlowError, Request, Signal, Sleep, Step, StepError, WaitFor, fail, sleep,
    step, wait_for,
};
pub use node::{Node, NodeError, Register, Workflow};
pub use shape::Shape;

/// Runs steps together: `let (a, b) = parallel!(step(..), step(..)).await?;`
#[macro_export]
macro_rules! parallel {
    ($($step:expr),+ $(,)?) => {
        async { ::core::result::Result::<_, $crate::StepError>::Ok(($($step.await?,)+)) }
    };
}

/// Everything a workflow or node file uses.
pub mod prelude {
    pub use crate::{
        Auth, Ctx, Flow, Node, NodeError, Register, Request, Shape, Signal, Workflow, fail, node,
        parallel, sleep, step, wait_for, workflow,
    };
}
