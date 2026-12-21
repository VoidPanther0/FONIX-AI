// Mirrors FONIX-GEN1/Fonix/main/.
// Wired from the crate root (FonixAI/main.rs) through
// `#[path = "main/mod.rs"] mod electron_main;` because a Rust module cannot be
// named `main` when the crate root file is main.rs.

pub mod bootstrap;
pub mod ipc;
pub mod shared;
