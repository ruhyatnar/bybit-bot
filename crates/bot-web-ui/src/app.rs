//! Akar aplikasi: pilih tampilan dari path, kerangka dasbor, polling, dan tema.

use std::time::Duration;

use leptos::ev;
use leptos::mount::mount_to_body;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::prelude::*;

use crate::api;
use crate::format;
use crate::pages::{audit::Audit, login::Login, overview::Overview, system::System, trade::Trade};
use crate::route::{self, Page, View};
use crate::types::StateView;

const THEME_KEY: &str = "bot-web-theme";
const STATE_POLL: Duration = Duration::from_secs(10);
const PAGE_POLL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Conn {
    Checking,
    Online,
    Offline,
}

/// Keadaan bersama seluruh dasbor; semua anggota Copy.
#[derive(Clone, Copy)]
pub struct Ctx {
    pub state: RwSignal<Option<StateView>>,
    pub state_error: RwSignal<Option<String>>,
    pub conn: RwSignal<Conn>,
    pub updated_ms: RwSignal<Option<f64>>,
    pub now_ms: RwSignal<f64>,
    /// Dinaikkan untuk memuat ulang data halaman aktif.
    pub tick: RwSignal<u32>,
    pub page: RwSignal<Page>,
    pub dark: RwSignal<bool>,
    pub flash: RwSignal<Option<String>>,
}

impl Ctx {
    fn new() -> Self {
        Self {
            state: RwSignal::new(None),
            state_error: RwSignal::new(None),
            conn: RwSignal::new(Conn::Checking),
            updated_ms: RwSignal::new(None),
            now_ms: RwSignal::new(js_sys::Date::now()),
            tick: RwSignal::new(0),
            page: RwSignal::new(current_page()),
            dark: RwSignal::new(current_theme_is_dark()),
            flash: RwSignal::new(None),
        }
    }

    pub fn load_state(self) {
        spawn_local(async move {
            match api::get::<StateView>("/api/state").await {
                Ok(s) => {
                    api::set_csrf(&s.csrf_token);
                    self.state.try_set(Some(s));
                    self.state_error.try_set(None);
                    self.conn.try_set(Conn::Online);
                    self.updated_ms.try_set(Some(js_sys::Date::now()));
                }
                Err(e) => {
                    self.state_error.try_set(Some(e.message));
                    self.conn.try_set(Conn::Offline);
                }
            }
        });
    }

    pub fn refresh(self) {
        self.load_state();
        self.tick.update(|t| *t += 1);
    }
}

fn current_page() -> Page {
    let hash = window().location().hash().unwrap_or_default();
    route::page_for_hash(&hash)
}

fn visible() -> bool {
    document().visibility_state() == web_sys::VisibilityState::Visible
}

fn storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

fn current_theme_is_dark() -> bool {
    storage()
        .and_then(|s| s.get_item(THEME_KEY).ok().flatten())
        .is_none_or(|v| v != "light")
}

fn apply_theme(dark: bool) {
    if let Some(root) = document().document_element() {
        let _ = if dark {
            root.remove_attribute("data-theme")
        } else {
            root.set_attribute("data-theme", "light")
        };
    }
}

fn save_theme(dark: bool) {
    if let Some(s) = storage() {
        let _ = s.set_item(THEME_KEY, if dark { "dark" } else { "light" });
    }
}

#[wasm_bindgen(start)]
pub fn start() {
    if let Some(boot) = document().get_element_by_id("boot-status") {
        boot.remove();
    }
    apply_theme(current_theme_is_dark());
    mount_to_body(App);
}

#[component]
fn App() -> impl IntoView {
    let path = window().location().pathname().unwrap_or_default();
    match route::view_for_path(&path) {
        View::Login => view! { <Login/> }.into_any(),
        View::Dashboard => view! { <Dashboard/> }.into_any(),
    }
}

#[component]
fn Dashboard() -> impl IntoView {
    let ctx = Ctx::new();
    provide_context(ctx);
    ctx.load_state();

    let clock = set_interval_with_handle(
        move || ctx.now_ms.set(js_sys::Date::now()),
        Duration::from_secs(1),
    );
    let state_poll = set_interval_with_handle(
        move || {
            if visible() {
                ctx.load_state();
            }
        },
        STATE_POLL,
    );
    let page_poll = set_interval_with_handle(
        move || {
            if visible() {
                ctx.tick.update(|t| *t += 1);
            }
        },
        PAGE_POLL,
    );
    let on_hash = window_event_listener(ev::hashchange, move |_| ctx.page.set(current_page()));
    let on_visible = window_event_listener(ev::visibilitychange, move |_| {
        if visible() {
            ctx.refresh();
        }
    });
    on_cleanup(move || {
        for handle in [clock, state_poll, page_poll].into_iter().flatten() {
            handle.clear();
        }
        on_hash.remove();
        on_visible.remove();
    });

    view! {
        <a class="skip-link" href="#main">"Lompat ke konten utama"</a>
        <div class="shell">
            <Nav/>
            <div class="frame">
                <Topbar/>
                <main id="main" class="main" tabindex="-1">
                    <Show when=move || ctx.flash.get().is_some() fallback=|| ()>
                        <p class="notice">{move || ctx.flash.get().unwrap_or_default()}</p>
                    </Show>
                    {move || match ctx.page.get() {
                        Page::Ringkasan => view! { <Overview/> }.into_any(),
                        Page::Trade => view! { <Trade/> }.into_any(),
                        Page::Audit => view! { <Audit/> }.into_any(),
                        Page::Sistem => view! { <System/> }.into_any(),
                    }}
                </main>
            </div>
        </div>
    }
}

fn nav_icon(page: Page) -> AnyView {
    match page {
        Page::Ringkasan => view! {
            <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M3 11l9-8 9 8"/>
                <path d="M5 10v10h14V10"/>
            </svg>
        }
        .into_any(),
        Page::Trade => view! {
            <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M3 17l6-6 4 4 8-8"/>
                <path d="M15 7h6v6"/>
            </svg>
        }
        .into_any(),
        Page::Audit => view! {
            <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M9 6h12M9 12h12M9 18h12"/>
                <path d="M4 6h1M4 12h1M4 18h1"/>
            </svg>
        }
        .into_any(),
        Page::Sistem => view! {
            <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M4 7h9M17 7h3M4 17h3M11 17h9"/>
                <circle cx="15" cy="7" r="2"/>
                <circle cx="9" cy="17" r="2"/>
            </svg>
        }
        .into_any(),
    }
}

#[component]
fn Nav() -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    view! {
        <nav class="nav" aria-label="Navigasi utama">
            <div class="nav-brand">
                <span class="nav-brand-name">"Bybit Bot"</span>
                <span class="nav-brand-sub">"Monitor spot, hanya baca"</span>
            </div>
            <ul class="nav-list">
                {Page::ALL
                    .into_iter()
                    .map(|page| {
                        view! {
                            <li>
                                <a
                                    class="nav-link"
                                    href=page.hash()
                                    aria-current=move || (ctx.page.get() == page).then_some("page")
                                >
                                    {nav_icon(page)}
                                    <span>{page.title()}</span>
                                </a>
                            </li>
                        }
                    })
                    .collect_view()}
            </ul>
            <p class="nav-note">"Satu-satunya aksi tulis dari web adalah kill switch."</p>
        </nav>
    }
}

#[component]
fn Topbar() -> impl IntoView {
    let ctx = expect_context::<Ctx>();

    let pair = move || {
        ctx.state
            .get()
            .map(|s| format!("{} / {}", s.symbol, s.timeframe))
            .unwrap_or_else(|| "Memuat...".to_string())
    };
    let mode = move || {
        ctx.state
            .get()
            .map(|s| (s.mode.to_uppercase(), s.live_trading))
    };
    let ago = move || match ctx.updated_ms.get() {
        Some(at) => format::updated_ago(((ctx.now_ms.get() - at) / 1000.0) as i64),
        None => "Belum diperbarui".to_string(),
    };
    let conn_text = move || match ctx.conn.get() {
        Conn::Checking => "Memeriksa",
        Conn::Online => "Terhubung",
        Conn::Offline => "Terputus",
    };
    let conn_class = move || match ctx.conn.get() {
        Conn::Checking => "conn conn--checking",
        Conn::Online => "conn conn--online",
        Conn::Offline => "conn conn--offline",
    };
    let logout = move |_| {
        spawn_local(async move {
            match api::logout().await {
                Ok(_) => api::goto_login(),
                Err(e) if e.status == 401 => api::goto_login(),
                Err(e) => ctx.flash.set(Some(format!(
                    "Gagal keluar: {} Sesi masih aktif.",
                    e.message
                ))),
            }
        });
    };
    let toggle_theme = move |_| {
        let dark = !ctx.dark.get_untracked();
        apply_theme(dark);
        save_theme(dark);
        ctx.dark.set(dark);
    };

    view! {
        <header class="topbar">
            <div class="topbar-id">
                <span class="pair num">{pair}</span>
                {move || {
                    mode()
                        .map(|(text, live)| {
                            let class = if live { "badge badge--live" } else { "badge" };
                            view! { <span class=class>{text}</span> }
                        })
                }}
                <span class=conn_class>
                    <span class="conn-shape" aria-hidden="true"></span>
                    {conn_text}
                </span>
            </div>
            <div class="topbar-actions">
                <span class="updated num">{ago}</span>
                <button type="button" class="btn" on:click=move |_| ctx.refresh()>"Muat ulang"</button>
                <button type="button" class="btn" on:click=toggle_theme>
                    {move || if ctx.dark.get() { "Tema terang" } else { "Tema gelap" }}
                </button>
                <button type="button" class="btn" on:click=logout>"Keluar"</button>
            </div>
        </header>
    }
}
