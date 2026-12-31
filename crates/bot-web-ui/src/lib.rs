//! Frontend Leptos (CSR, WebAssembly) untuk bot-web. Hanya klien API JSON yang sudah ada;
//! tidak ada SSR atau server function. Modul murni dites di host, sisanya hanya wasm32.

pub mod format;
pub mod headline;
pub mod kill;
pub mod pnl;
pub mod route;
pub mod types;

#[cfg(target_arch = "wasm32")]
mod api;
#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod chart;
#[cfg(target_arch = "wasm32")]
mod pages;
