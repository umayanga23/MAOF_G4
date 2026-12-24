//! Third-party MCP tool servers that run on this PC.
//!
//! * [`registry`] searches the public MCP registry. It is a directory, not a
//!   safety check: anyone can publish there, so nothing is run without the user.
//! * [`store`] keeps the servers the user added, their tools and the user's
//!   "ask me first" choices. Secret values are never written here.
//! * [`client`] starts a server and speaks MCP with it over stdio.
//! * [`schema`] turns any tool's input schema into the small subset local
//!   models can be constrained to, and turns their arguments back.
pub mod client;
pub mod registry;
pub mod schema;
pub mod store;

pub use client::Session;
pub use store::{Field, Server, Store, Tool};
