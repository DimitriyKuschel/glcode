//! `glcode-common`: small helpers shared by the GLCode backend crates.
//!
//! Before this crate existed, the same logic was re-implemented (with diverging behaviour) in
//! several crates: `.env` parsing in `core` and `db`, PATH lookup in four places, shell quoting
//! in `core` and `ui`, per-user config paths in three different ways, and every file save
//! used a truncating `fs::write`. Keep this crate small (only `dirs` and `libc`) and
//! free of any GUI toolkit.

pub mod dotenv;
pub mod fsio;
pub mod js;
pub mod paths;
pub mod process;
pub mod shell;
pub mod startup;
pub mod text;

pub use dotenv::parse_dotenv;
pub use fsio::{atomic_write, write_private};
pub use shell::{find_executable, is_executable, shell_join, shell_quote};
