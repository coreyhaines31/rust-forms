//! A tiny self-hosted form endpoint. `POST /submit` stores a form or JSON submission as one line
//! of JSON on local disk, and `GET /submissions` lists them for the owner.
//!
//! This is the Rust version of [blood-forms](https://github.com/coreyhaines31/blood-forms).

pub mod forms;
pub mod http;
pub mod json;
pub mod notify;
