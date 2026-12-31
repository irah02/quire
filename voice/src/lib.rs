//! Speaks English text with a natural voice, on this computer. Nothing that
//! is read leaves it.
//!
//! [`files`] lists what has to be fetched once; [`Reader`] does the rest.

pub mod files;
mod reader;
mod sound;
mod voice;
mod words;

pub use files::{FILES, File, PEOPLE, Person, missing};
pub use reader::{Reader, State};
