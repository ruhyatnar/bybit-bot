//! Bagian bersama halaman: pemuatan data, tabel, dan keadaan kosong/galat yang jujur.

pub mod audit;
pub mod login;
pub mod overview;
pub mod system;
pub mod trade;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::de::DeserializeOwned;

use crate::api::{self, ApiErr};
use crate::app::Ctx;
use crate::types::Items;

pub const DB_UNAVAILABLE: &str = "Database tidak tersedia.";

#[derive(Clone, PartialEq)]
pub enum Load<T> {
    Loading,
    Ready(T),
    Failed(ApiErr),
}

/// Memuat `path` saat komponen dibuat dan setiap `tick` naik. Sinyal hanya berubah bila
/// hasilnya berbeda, supaya grafik tidak digambar ulang tanpa perubahan data.
pub fn use_fetch<T>(path: &'static str) -> RwSignal<Load<T>>
where
    T: DeserializeOwned + PartialEq + Send + Sync + 'static,
{
    let ctx = expect_context::<Ctx>();
    let sig = RwSignal::new(Load::Loading);
    Effect::new(move |_| {
        ctx.tick.track();
        spawn_local(async move {
            let next = match api::get::<T>(path).await {
                Ok(v) => Load::Ready(v),
                Err(e) => Load::Failed(e),
            };
            if sig.try_with_untracked(|cur| *cur != next) == Some(true) {
                sig.try_set(next);
            }
        });
    });
    sig
}

#[component]
pub fn Problem(title: String, desc: String) -> impl IntoView {
    view! {
        <div class="state-block">
            <p class="state-title">{title}</p>
            <p class="state-desc">{desc}</p>
        </div>
    }
}

/// Atribusi yang diwajibkan lisensi Lightweight Charts (NOTICE dan tautan ke tradingview.com).
pub fn chart_credit() -> impl IntoView {
    view! {
        <p class="note credit">
            "Grafik: TradingView Lightweight Charts™, Copyright (c) 2026 TradingView, Inc. "
            <a href="https://www.tradingview.com/" target="_blank" rel="noopener noreferrer">
                "tradingview.com"
            </a>
        </p>
    }
}

pub fn loading() -> impl IntoView {
    view! { <p class="state-desc">"Memuat..."</p> }
}

/// Galat endpoint PostgreSQL; 503 berarti database tidak tersedia.
pub fn db_problem(e: &ApiErr, what: &str) -> AnyView {
    let (title, desc) = if e.status == 503 {
        (
            DB_UNAVAILABLE.to_string(),
            "Pastikan PostgreSQL berjalan dan DATABASE_URL benar. Tidak ada angka sintetis yang ditampilkan.".to_string(),
        )
    } else {
        (format!("Gagal memuat {what}."), e.message.clone())
    };
    view! { <Problem title desc/> }.into_any()
}

pub struct Cell {
    pub text: String,
    pub class: &'static str,
}

impl Cell {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            class: "",
        }
    }

    pub fn num(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            class: "num",
        }
    }

    pub fn pnl(value: f64, decimals: usize) -> Self {
        let class = if value > 0.0 {
            "num pos"
        } else if value < 0.0 {
            "num neg"
        } else {
            "num"
        };
        Self {
            text: crate::format::signed(value, decimals),
            class,
        }
    }
}

/// `heads`: (judul, rata kanan).
pub struct TableSpec {
    pub caption: &'static str,
    pub heads: &'static [(&'static str, bool)],
    pub empty_title: &'static str,
    pub empty_desc: &'static str,
}

fn table(spec: &'static TableSpec, rows: Vec<Vec<Cell>>) -> impl IntoView {
    view! {
        <div class="table-scroll" role="region" aria-label=spec.caption tabindex="0">
            <table class="data">
                <caption class="sr-only">{spec.caption}</caption>
                <thead>
                    <tr>
                        {spec
                            .heads
                            .iter()
                            .map(|(name, num)| {
                                view! { <th scope="col" class=if *num { "num" } else { "" }>{*name}</th> }
                            })
                            .collect_view()}
                    </tr>
                </thead>
                <tbody>
                    {rows
                        .into_iter()
                        .map(|cells| {
                            view! {
                                <tr>
                                    {cells
                                        .into_iter()
                                        .map(|c| view! { <td class=c.class>{c.text}</td> })
                                        .collect_view()}
                                </tr>
                            }
                        })
                        .collect_view()}
                </tbody>
            </table>
        </div>
    }
}

/// Tabel dari endpoint `{items: [...]}` dengan keadaan memuat, galat, dan kosong.
pub fn list_view<T>(
    load: RwSignal<Load<Items<T>>>,
    spec: &'static TableSpec,
    what: &'static str,
    row: fn(&T) -> Vec<Cell>,
) -> impl IntoView
where
    T: Clone + Send + Sync + 'static,
{
    move || match load.get() {
        Load::Loading => loading().into_any(),
        Load::Failed(e) => db_problem(&e, what),
        Load::Ready(list) if list.items.is_empty() => view! {
            <Problem title=spec.empty_title.to_string() desc=spec.empty_desc.to_string()/>
        }
        .into_any(),
        Load::Ready(list) => table(spec, list.items.iter().map(row).collect()).into_any(),
    }
}

pub fn fact(label: &'static str, value: impl IntoView + 'static) -> impl IntoView {
    view! {
        <div class="fact">
            <dt>{label}</dt>
            <dd class="num">{value}</dd>
        </div>
    }
}
